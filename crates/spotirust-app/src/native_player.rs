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
use spotirust_core::models::RepeatMode;
use std::path::Path;

pub const LIBRESPOT_AUTH_CACHE_FILE: &str = "librespot_auth.json";

/// Commands sent from the UI/app loop to the native `librespot` playback worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCmd {
    Activate,
    PlayUri(String),
    PlayTrackList(Vec<String>),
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
    VolumeChanged(u8),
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
    use librespot_connect::{ConnectConfig, LoadRequest, LoadRequestOptions, Spirc};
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
    use librespot_playback::mixer::{self, MixerConfig};
    use librespot_playback::player::{Player, PlayerEvent};
    use spotirust_audio::backend::{AudioBackend, AudioQuality};
    use spotirust_audio::decoder::{DitherMode, PcmConverter};
    use spotirust_audio::engine::SoftKneeLimiter;
    use spotirust_audio::webos::WebOsAudioBackend;
    use spotirust_core::models::RepeatMode;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, AtomicU8, Ordering as AtomicOrdering};
    use std::sync::{mpsc as std_mpsc, Arc};
    use std::thread;
    use std::time::Duration;
    use tokio::sync::mpsc as tokio_mpsc;

    const WEBOS_APP_ID: &str = "com.spotirust.app";
    const SAMPLE_RATE_HZ: u32 = 44_100;
    const PCM_BACKPRESSURE_SLEEP_MS: u64 = 10;
    const PCM_BACKPRESSURE_MAX_RETRIES: u32 = 200; // ~2.0s before surfacing a stall error
    const INITIAL_BACKOFF_SECS: u64 = 1;
    const MAX_BACKOFF_SECS: u64 = 30;
    const POSITION_UPDATE_MS: u64 = 1_000;
    const SINK_SCRATCH_CAPACITY_BYTES: usize = 16_384;
    const DEFAULT_INITIAL_VOLUME_PCT: u8 = 80;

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

    pub(crate) struct WebOsLibrespotSink {
        app_id: String,
        backend: Option<WebOsAudioBackend>,
        converter: PcmConverter,
        limiter: SoftKneeLimiter,
        pcm_scratch: Vec<u8>,
        crossfade: CrossfadeShared,
        last_epoch: u32,
        fade_in_pos: u64,
        fade_in_len: u64,
        smooth_gain: f64,
    }

    impl WebOsLibrespotSink {
        #[cfg(test)]
        pub(crate) fn new(app_id: &str) -> Self {
            Self::new_with_crossfade(app_id, CrossfadeShared::new())
        }

        pub(crate) fn new_with_crossfade(app_id: &str, crossfade: CrossfadeShared) -> Self {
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
                converter: PcmConverter::new(DitherMode::Tpdf),
                limiter: SoftKneeLimiter::new(SAMPLE_RATE_HZ as f64),
                pcm_scratch: Vec::with_capacity(SINK_SCRATCH_CAPACITY_BYTES),
                last_epoch: crossfade.track_epoch.load(AtomicOrdering::Relaxed),
                crossfade,
                fade_in_pos: 0,
                fade_in_len: 0,
                smooth_gain: 1.0,
            }
        }

        #[cfg(test)]
        pub(crate) fn pcm_scratch_capacity(&self) -> usize {
            self.pcm_scratch.capacity()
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
            tv_log::log_line("NATIVE", "Sink::start");
            self.limiter.reset();
            let backend = self.ensure_backend();
            backend
                .load_stream("pcm://librespot", AudioQuality::High320)
                .map_err(|e| {
                    let msg = format!("load_stream failed: {}", e);
                    tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                    SinkError::StateChange(msg)
                })?;
            let _ = backend.set_sample_rate(SAMPLE_RATE_HZ);
            let _ = backend.set_volume(1.0);
            backend.play().map_err(|e| {
                let msg = format!("play failed: {}", e);
                tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                SinkError::StateChange(msg)
            })?;
            Ok(())
        }

        fn stop(&mut self) -> SinkResult<()> {
            tv_log::log_line("NATIVE", "Sink::stop");
            if let Some(ref mut backend) = self.backend {
                let _ = backend.pause();
                backend.flush_buffers();
            }
            self.limiter.reset();
            Ok(())
        }

        fn write(&mut self, packet: AudioPacket, _converter: &mut Converter) -> SinkResult<()> {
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
                            self.fade_in_len = (in_secs * SAMPLE_RATE_HZ as f64) as u64 * 2;
                            self.fade_in_pos = 0;
                            self.smooth_gain = 0.0;
                        } else {
                            self.fade_in_len = 0;
                            self.fade_in_pos = 0;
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
                        let slew = 1.0 / (SAMPLE_RATE_HZ as f64 * 0.04 * 2.0);
                        for s in samples.iter_mut() {
                            let in_gain = if self.fade_in_pos < self.fade_in_len && self.fade_in_len > 0 {
                                let t = self.fade_in_pos as f64 / self.fade_in_len as f64;
                                self.fade_in_pos += 1;
                                (t * std::f64::consts::FRAC_PI_2).sin()
                            } else {
                                1.0
                            };
                            let target = (in_gain * out_target).clamp(0.0, 1.0);
                            let diff = target - self.smooth_gain;
                            if diff.abs() <= slew {
                                self.smooth_gain = target;
                            } else {
                                self.smooth_gain += diff.signum() * slew;
                            }
                            *s *= self.smooth_gain;
                        }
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
                                let _ = ev_tx.send(NativeEvent::Disconnected(msg.clone()));
                                let _ = ev_tx.send(NativeEvent::Error(msg));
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
                        let _ = ev_tx_err.send(NativeEvent::Disconnected(msg.clone()));
                        let _ = ev_tx_err.send(NativeEvent::Error(msg));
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
                        let _ = ev_tx.send(NativeEvent::Disconnected(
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
        let _ = ev_tx.send(NativeEvent::Connecting);

        let session = Session::new(session_config, cache.clone());

        let mixer_builder = match mixer::find(Some("softvol")).or_else(|| mixer::find(None)) {
            Some(builder) => builder,
            None => {
                let msg = "No librespot software mixer available".to_string();
                tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                let _ = ev_tx.send(NativeEvent::Disconnected(msg.clone()));
                let _ = ev_tx.send(NativeEvent::Error(msg));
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
                let _ = ev_tx.send(NativeEvent::Disconnected(msg.clone()));
                let _ = ev_tx.send(NativeEvent::Error(msg));
                return SessionExit::ReconnectBackoff;
            }
        };

        let player = Player::new(
            build_player_config(),
            session.clone(),
            mixer.get_soft_volume(),
            {
            let cf = crossfade.clone();
            move || Box::new(WebOsLibrespotSink::new_with_crossfade(WEBOS_APP_ID, cf.clone()))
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
                        let _ = ev_tx.send(NativeEvent::Disconnected(msg.clone()));
                        let _ = ev_tx.send(NativeEvent::Error(msg));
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
            move || Box::new(WebOsLibrespotSink::new_with_crossfade(WEBOS_APP_ID, cf.clone()))
        },
                            );
                            if let Ok(pair) = Spirc::new(
                                connect_config,
                                retry_session,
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
                                    pair.0,
                                    pair.1,
                                    retry_player,
                                    resolved_device_id,
                                    device_name,
                                    config_dir,
                                    cmd_rx,
                                    ev_tx,
                                    crossfade.clone(),
                                )
                                .await;
                            }
                        }
                    }
                }

                let err_str = err.to_string();
                let msg = format!("Spotify Connect authentication failed: {}", err_str);
                tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                let _ = ev_tx.send(NativeEvent::Disconnected(msg.clone()));
                let _ = ev_tx.send(NativeEvent::Error(msg));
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
            spirc,
            spirc_task,
            player,
            resolved_device_id,
            device_name,
            config_dir,
            cmd_rx,
            ev_tx,
            crossfade,
        )
        .await
    }

    async fn run_connected_loop<F: std::future::Future<Output = ()>>(
        spirc: Spirc,
        spirc_task: F,
        player: std::sync::Arc<Player>,
        resolved_device_id: String,
        device_name: &str,
        config_dir: Option<&std::path::Path>,
        cmd_rx: &mut tokio_mpsc::UnboundedReceiver<NativeCmd>,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
        crossfade: CrossfadeShared,
    ) -> SessionExit {
        let _ = ev_tx.send(NativeEvent::Connected {
            device_id: resolved_device_id,
            device_name: device_name.to_string(),
        });

        let mut player_events = player.get_player_event_channel();
        let mut current_track_duration_ms: u32 = 0;
        let mut is_playing = false;
        tokio::pin!(spirc_task);

        loop {
            tokio::select! {
                _ = &mut spirc_task => {
                    let msg = "Spotify Connect session closed; reconnecting".to_string();
                    tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                    let _ = ev_tx.send(NativeEvent::Stopped);
                    let _ = ev_tx.send(NativeEvent::Disconnected(msg.clone()));
                    let _ = ev_tx.send(NativeEvent::Error(msg));
                    return SessionExit::ReconnectBackoff;
                }
                maybe_ev = player_events.recv() => {
                    match maybe_ev {
                        Some(ev) => forward_player_event(ev, &mut is_playing, &mut current_track_duration_ms, &crossfade, ev_tx),
                        None => {
                            let msg = "Player event channel closed; reconnecting".to_string();
                            tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                            let _ = ev_tx.send(NativeEvent::Stopped);
                            let _ = ev_tx.send(NativeEvent::Disconnected(msg));
                            return SessionExit::ReconnectBackoff;
                        }
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(NativeCmd::Shutdown) | None => {
                            tv_log::log_line("NATIVE", "Disconnected: shutdown requested");
                            let _ = spirc.shutdown();
                            let _ = ev_tx.send(NativeEvent::Stopped);
                            let _ = ev_tx.send(NativeEvent::Disconnected("Shutdown".to_string()));
                            return SessionExit::Shutdown;
                        }
                        Some(NativeCmd::AuthenticatePlaybackToken(new_token)) => {
                            tv_log::log_line(
                                "NATIVE",
                                "Updating playback token; reconnecting Spirc",
                            );
                            let _ = spirc.shutdown();
                            let _ = ev_tx.send(NativeEvent::Disconnected(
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
                            let _ = ev_tx.send(NativeEvent::Disconnected(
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
                        Some(cmd) => {
                            dispatch_spirc_command(&spirc, cmd, ev_tx);
                        }
                    }
                }
            }
        }
    }

    fn dispatch_spirc_command(
        spirc: &Spirc,
        cmd: NativeCmd,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) {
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
                let opts = LoadRequestOptions {
                    start_playing: true,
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
                    let _ = ev_tx.send(NativeEvent::Error(msg));
                    return;
                }
                tv_log::log_line(
                    "NATIVE",
                    &format!("PlayTrackList count={} (activating Spirc first)", valid_uris.len()),
                );
                let opts = LoadRequestOptions {
                    start_playing: true,
                    ..LoadRequestOptions::default()
                };
                if let Err(e) = spirc.activate() {
                    tv_log::log_line("NATIVE", &format!("spirc.activate warning: {}", e));
                }
                spirc.load(LoadRequest::from_tracks(valid_uris, opts))
            }
            NativeCmd::QueueUri(uri) => match SpotifyUri::from_uri(&uri) {
                Ok(_) => {
                    tv_log::log_line("NATIVE", &format!("QueueUri uri={}", uri));
                    let opts = LoadRequestOptions {
                        start_playing: true,
                        ..LoadRequestOptions::default()
                    };
                    let _ = spirc.activate();
                    spirc.load(LoadRequest::from_tracks(vec![uri], opts))
                }
                Err(err) => {
                    let msg = format!("Invalid Spotify URI '{}': {}", uri, err);
                    tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                    let _ = ev_tx.send(NativeEvent::Error(msg));
                    return;
                }
            },
            NativeCmd::Pause => {
                tv_log::log_line("NATIVE", "Cmd::Pause");
                spirc.pause()
            }
            NativeCmd::Resume => {
                tv_log::log_line("NATIVE", "Cmd::Resume");
                let _ = spirc.activate();
                spirc.play()
            }
            NativeCmd::Next => {
                tv_log::log_line("NATIVE", "Cmd::Next");
                let _ = spirc.activate();
                spirc.next()
            }
            NativeCmd::Prev => {
                tv_log::log_line("NATIVE", "Cmd::Prev");
                let _ = spirc.activate();
                spirc.prev()
            }
            NativeCmd::SeekMs(position_ms) => {
                tv_log::log_line("NATIVE", &format!("Cmd::SeekMs({})", position_ms));
                let _ = spirc.activate();
                spirc.set_position_ms(position_ms)
            }
            NativeCmd::SetVolume(vol_pct) => {
                tv_log::log_line("NATIVE", &format!("Cmd::SetVolume({}%)", vol_pct));
                spirc.set_volume(volume_u8_to_u16(vol_pct))
            }
            NativeCmd::SetShuffle(enabled) => {
                let _ = spirc.activate();
                spirc.shuffle(enabled)
            }
            NativeCmd::SetRepeat(mode) => {
                let _ = spirc.activate();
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
            | NativeCmd::Shutdown => Ok(()),
        };

        if let Err(err) = res {
            let msg = format!("Spotify Connect command failed: {}", err);
            tv_log::log_line("NATIVE", &format!("Error: {}", msg));
            let _ = ev_tx.send(NativeEvent::Error(msg));
        }
    }

    fn forward_player_event(
        ev: PlayerEvent,
        is_playing: &mut bool,
        current_track_duration_ms: &mut u32,
        crossfade: &CrossfadeShared,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) {
        match ev {
            PlayerEvent::TrackChanged { audio_item } => {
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

                let _ = ev_tx.send(NativeEvent::TrackChanged {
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
                let cf_secs = crossfade.secs.load(AtomicOrdering::Relaxed) as u32;
                if cf_secs > 0 && *current_track_duration_ms > cf_secs * 1000 {
                    let rem = current_track_duration_ms.saturating_sub(position_ms);
                    let fade_ms = cf_secs * 1000;
                    if rem < fade_ms {
                        let frac = (rem as f32 / fade_ms as f32).clamp(0.0, 1.0);
                        crossfade.out_gain_permille.store((frac * 1000.0) as u32, AtomicOrdering::Relaxed);
                    } else {
                        crossfade.out_gain_permille.store(1000, AtomicOrdering::Relaxed);
                    }
                } else {
                    crossfade.out_gain_permille.store(1000, AtomicOrdering::Relaxed);
                }
                if !*is_playing {
                    tv_log::log_line(
                        "NATIVE",
                        &format!("PlayerEvent::Playing position_ms={}", position_ms),
                    );
                }
                *is_playing = true;
                let _ = ev_tx.send(NativeEvent::Playing { position_ms });
            }
            PlayerEvent::Paused { position_ms, .. } => {
                *is_playing = false;
                let _ = ev_tx.send(NativeEvent::Paused { position_ms });
            }
            PlayerEvent::Stopped { .. } => {
                *is_playing = false;
                let _ = ev_tx.send(NativeEvent::Stopped);
            }
            PlayerEvent::PositionChanged { position_ms, .. }
            | PlayerEvent::PositionCorrection { position_ms, .. }
            | PlayerEvent::Seeked { position_ms, .. } => {
                if *is_playing {
                    let _ = ev_tx.send(NativeEvent::Playing { position_ms });
                } else {
                    let _ = ev_tx.send(NativeEvent::Paused { position_ms });
                }
            }
            PlayerEvent::VolumeChanged { volume } => {
                let _ = ev_tx.send(NativeEvent::VolumeChanged(volume_u16_to_u8(volume)));
            }
            PlayerEvent::Unavailable { track_id, .. } => {
                let uri_str = track_id
                    .to_uri()
                    .unwrap_or_else(|_| format!("{:?}", track_id));
                let msg = format!("Track unavailable: {}", uri_str);
                tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                let _ = ev_tx.send(NativeEvent::Error(msg));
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
}
