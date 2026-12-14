#![cfg_attr(not(feature = "native-playback"), allow(dead_code))]
//! Native autonomous Spotify playback engine for LG webOS 3.5 TVs.
//!
//! Bridges `librespot 0.8` (`Session` + `Player` + `Spirc` + `SoftMixer`) directly into
//! `spotirust_audio::WebOsAudioBackend` via a custom `Sink` with soft-knee limiting and
//! TPDF dithering (`f64 -> s16le`).
//!
//! When compiled without `--features native-playback` (e.g. local `rustc 1.63.0` checks),
//! provides the exact same public API as a zero-overhead stub with `is_supported() == false`.

use spotirust_core::models::RepeatMode;

/// Commands sent from the UI/app loop to the native `librespot` playback worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCmd {
    PlayUri(String),
    QueueUri(String),
    Pause,
    Resume,
    Next,
    Prev,
    SeekMs(u32),
    SetVolume(u8),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    UpdateAccessToken(String),
    Shutdown,
}

/// Asynchronous playback and connection events emitted by the native `librespot` worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeEvent {
    Connected {
        device_id: String,
        device_name: String,
    },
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

// ============================================================================
// Native playback implementation (`--features native-playback`)
// ============================================================================

#[cfg(feature = "native-playback")]
mod imp {
    use super::{is_single_item_uri, volume_u16_to_u8, volume_u8_to_u16, NativeCmd, NativeEvent};
    use crate::tv_log;
    use librespot_connect::{ConnectConfig, LoadRequest, LoadRequestOptions, Spirc};
    use librespot_core::authentication::Credentials;
    use librespot_core::config::{DeviceType, SessionConfig};
    use librespot_core::{Session, SpotifyUri};
    use librespot_metadata::audio::UniqueFields;
    use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
    use librespot_playback::config::{Bitrate, PlayerConfig, VolumeCtrl};
    use librespot_playback::convert::Converter;
    use librespot_playback::decoder::AudioPacket;
    use librespot_playback::mixer::{self, MixerConfig};
    use librespot_playback::player::{Player, PlayerEvent};
    use spotirust_audio::backend::{AudioBackend, AudioQuality};
    use spotirust_audio::decoder::{DitherMode, PcmConverter};
    use spotirust_audio::engine::SoftKneeLimiter;
    use spotirust_audio::webos::WebOsAudioBackend;
    use spotirust_core::models::RepeatMode;
    use std::sync::mpsc as std_mpsc;
    use std::thread;
    use std::time::Duration;
    use tokio::sync::mpsc as tokio_mpsc;

    const WEBOS_APP_ID: &str = "com.spotirust.app";
    const SAMPLE_RATE_HZ: u32 = 44_100;
    const PCM_BACKPRESSURE_SLEEP_MS: u64 = 5;
    const PCM_BACKPRESSURE_MAX_RETRIES: u32 = 400; // ~2.0s before surfacing a stall error
    const INITIAL_BACKOFF_SECS: u64 = 1;
    const MAX_BACKOFF_SECS: u64 = 30;
    const POSITION_UPDATE_MS: u64 = 500;
    const DEFAULT_INITIAL_VOLUME_PCT: u8 = 80;

    /// Custom `librespot` audio sink routing decoded PCM through `SoftKneeLimiter` +
    /// TPDF `PcmConverter` (`f64 -> s16le`) directly into LG webOS `WebOsAudioBackend`.
    pub(crate) struct WebOsLibrespotSink {
        app_id: String,
        backend: Option<WebOsAudioBackend>,
        converter: PcmConverter,
        limiter: SoftKneeLimiter,
        pcm_scratch: Vec<u8>,
    }

    impl WebOsLibrespotSink {
        pub(crate) fn new(app_id: &str) -> Self {
            tv_log::log_line("NATIVE", &format!("WebOsLibrespotSink created (lazy audio init, app_id={})", app_id));
            Self {
                app_id: app_id.to_string(),
                backend: None,
                converter: PcmConverter::new(DitherMode::Tpdf),
                limiter: SoftKneeLimiter::new(SAMPLE_RATE_HZ as f64),
                pcm_scratch: Vec::with_capacity(8192),
            }
        }

        fn ensure_backend(&mut self) -> &mut WebOsAudioBackend {
            if self.backend.is_none() {
                tv_log::log_line("NATIVE", &format!("Opening WebOsAudioBackend lazily (app_id={})", self.app_id));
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
                            return Err(SinkError::OnWrite(
                                "WebOsAudioBackend PCM buffer stalled (backpressure timeout)"
                                    .to_string(),
                            ));
                        }
                        thread::sleep(Duration::from_millis(PCM_BACKPRESSURE_SLEEP_MS));
                    }
                    Ok(written) => {
                        offset += written;
                        zero_write_retries = 0;
                    }
                    Err(err) => {
                        return Err(SinkError::OnWrite(format!(
                            "WebOsAudioBackend feed_processed_pcm failed: {}",
                            err
                        )));
                    }
                }
            }

            Ok(())
        }
    }

    impl Sink for WebOsLibrespotSink {
        fn start(&mut self) -> SinkResult<()> {
            tv_log::log_line("NATIVE", "WebOsLibrespotSink::start");
            self.limiter.reset();
            let backend = self.ensure_backend();
            backend
                .load_stream("pcm://librespot", AudioQuality::High320)
                .map_err(|e| SinkError::StateChange(format!("load_stream failed: {}", e)))?;
            let _ = backend.set_sample_rate(SAMPLE_RATE_HZ);
            let _ = backend.set_volume(1.0);
            backend
                .play()
                .map_err(|e| SinkError::StateChange(format!("play failed: {}", e)))?;
            Ok(())
        }

        fn stop(&mut self) -> SinkResult<()> {
            tv_log::log_line("NATIVE", "WebOsLibrespotSink::stop");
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

    enum SessionExit {
        Shutdown,
        ReconnectImmediate(String),
        ReconnectBackoff,
    }

    /// Handle to the background native `librespot` playback runtime.
    pub struct NativePlayerHandle {
        cmd_tx: tokio_mpsc::UnboundedSender<NativeCmd>,
        ev_rx: std_mpsc::Receiver<NativeEvent>,
    }

    impl NativePlayerHandle {
        /// Starts the background 2-thread Tokio runtime and connects to Spotify Connect
        /// using the user's OAuth access token.
        pub fn start(access_token: String, device_name: String, device_id: String) -> Self {
            let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
            let (ev_tx, ev_rx) = std_mpsc::channel();

            tv_log::log_line("NATIVE", &format!("Starting native librespot thread (device={})", device_name));
            let _ = thread::Builder::new()
                .name("spotirust-librespot".to_string())
                .spawn(move || {
                    let ev_tx_err = ev_tx.clone();
                    let guard = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        let _ = rustls::crypto::ring::default_provider().install_default();
                        tv_log::log_line("NATIVE", "rustls ring CryptoProvider installed");

                        let rt = match tokio::runtime::Builder::new_multi_thread()
                            .worker_threads(2)
                            .enable_all()
                            .build()
                        {
                            Ok(rt) => {
                                tv_log::log_line("NATIVE", "Tokio runtime started (2 workers)");
                                rt
                            }
                            Err(err) => {
                                let msg = format!("Failed to start Tokio runtime: {}", err);
                                tv_log::log_line("NATIVE_ERR", &msg);
                                let _ = ev_tx.send(NativeEvent::Error(msg));
                                return;
                            }
                        };

                        rt.block_on(worker_loop(
                            access_token,
                            device_name,
                            device_id,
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
                        let _ = ev_tx_err.send(NativeEvent::Error(format!(
                            "Native player recovered from panic: {}",
                            detail
                        )));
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
        mut access_token: String,
        device_name: String,
        device_id: String,
        mut cmd_rx: tokio_mpsc::UnboundedReceiver<NativeCmd>,
        ev_tx: std_mpsc::Sender<NativeEvent>,
    ) {
        let mut backoff_secs = INITIAL_BACKOFF_SECS;

        loop {
            if access_token.trim().is_empty() {
                // Wait for a fresh token or shutdown without spinning.
                match cmd_rx.recv().await {
                    Some(NativeCmd::UpdateAccessToken(tok)) => {
                        access_token = tok;
                        backoff_secs = INITIAL_BACKOFF_SECS;
                        continue;
                    }
                    Some(NativeCmd::Shutdown) | None => return,
                    Some(_) => continue,
                }
            }

            let exit = run_session(
                &access_token,
                &device_name,
                &device_id,
                &mut cmd_rx,
                &ev_tx,
            )
            .await;

            match exit {
                SessionExit::Shutdown => return,
                SessionExit::ReconnectImmediate(new_token) => {
                    access_token = new_token;
                    backoff_secs = INITIAL_BACKOFF_SECS;
                }
                SessionExit::ReconnectBackoff => {
                    let sleep = tokio::time::sleep(Duration::from_secs(backoff_secs));
                    tokio::pin!(sleep);
                    backoff_secs = (backoff_secs.saturating_mul(2)).min(MAX_BACKOFF_SECS);

                    let mut woke_with_new_token = false;
                    loop {
                        tokio::select! {
                            _ = &mut sleep => break,
                            cmd = cmd_rx.recv() => {
                                match cmd {
                                    Some(NativeCmd::Shutdown) | None => return,
                                    Some(NativeCmd::UpdateAccessToken(new_token)) => {
                                        access_token = new_token;
                                        backoff_secs = INITIAL_BACKOFF_SECS;
                                        woke_with_new_token = true;
                                        break;
                                    }
                                    Some(_) => {}
                                }
                            }
                        }
                    }
                    if woke_with_new_token {
                        continue;
                    }
                }
            }
        }
    }

    async fn run_session(
        access_token: &str,
        device_name: &str,
        device_id: &str,
        cmd_rx: &mut tokio_mpsc::UnboundedReceiver<NativeCmd>,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) -> SessionExit {
        let mut session_config = SessionConfig::default();
        if !device_id.is_empty() {
            session_config.device_id = device_id.to_string();
        }
        let resolved_device_id = session_config.device_id.clone();

        let session = Session::new(session_config, None);

        let mixer_builder = match mixer::find(Some("softvol")).or_else(|| mixer::find(None)) {
            Some(builder) => builder,
            None => {
                let _ = ev_tx.send(NativeEvent::Error(
                    "No librespot software mixer available".to_string(),
                ));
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
                let _ = ev_tx.send(NativeEvent::Error(format!(
                    "Failed to initialize librespot mixer: {}",
                    err
                )));
                return SessionExit::ReconnectBackoff;
            }
        };

        let player_config = PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            gapless: true,
            normalisation: true,
            position_update_interval: Some(Duration::from_millis(POSITION_UPDATE_MS)),
            ..PlayerConfig::default()
        };

        let player = Player::new(
            player_config,
            session.clone(),
            mixer.get_soft_volume(),
            || Box::new(WebOsLibrespotSink::new(WEBOS_APP_ID)),
        );

        let connect_config = ConnectConfig {
            name: device_name.to_string(),
            device_type: DeviceType::Tv,
            initial_volume: volume_u8_to_u16(DEFAULT_INITIAL_VOLUME_PCT),
            ..ConnectConfig::default()
        };

        let credentials = Credentials::with_access_token(access_token);
        let (spirc, spirc_task) = match Spirc::new(
            connect_config,
            session.clone(),
            credentials,
            player.clone(),
            mixer.clone(),
        )
        .await
        {
            Ok(pair) => {
                tv_log::log_line("NATIVE", &format!("Spirc connected as '{}' (id={})", device_name, resolved_device_id));
                pair
            }
            Err(err) => {
                let msg = format!("Spotify Connect authentication failed: {}", err);
                tv_log::log_line("NATIVE_ERR", &msg);
                let _ = ev_tx.send(NativeEvent::Error(msg));
                return SessionExit::ReconnectBackoff;
            }
        };

        let _ = ev_tx.send(NativeEvent::Connected {
            device_id: resolved_device_id,
            device_name: device_name.to_string(),
        });

        let mut player_events = player.get_player_event_channel();
        let mut is_playing = false;
        tokio::pin!(spirc_task);

        loop {
            tokio::select! {
                _ = &mut spirc_task => {
                    let _ = ev_tx.send(NativeEvent::Stopped);
                    let _ = ev_tx.send(NativeEvent::Error(
                        "Spotify Connect session closed; reconnecting".to_string(),
                    ));
                    return SessionExit::ReconnectBackoff;
                }
                maybe_ev = player_events.recv() => {
                    match maybe_ev {
                        Some(ev) => forward_player_event(ev, &mut is_playing, ev_tx),
                        None => {
                            let _ = ev_tx.send(NativeEvent::Stopped);
                            return SessionExit::ReconnectBackoff;
                        }
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(NativeCmd::Shutdown) | None => {
                            let _ = spirc.shutdown();
                            let _ = ev_tx.send(NativeEvent::Stopped);
                            return SessionExit::Shutdown;
                        }
                        Some(NativeCmd::UpdateAccessToken(new_token)) => {
                            let _ = spirc.shutdown();
                            return SessionExit::ReconnectImmediate(new_token);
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
            NativeCmd::PlayUri(uri) => {
                let opts = LoadRequestOptions {
                    start_playing: true,
                    ..LoadRequestOptions::default()
                };
                let request = if is_single_item_uri(&uri) {
                    LoadRequest::from_tracks(vec![uri], opts)
                } else {
                    LoadRequest::from_context_uri(uri, opts)
                };
                spirc.load(request)
            }
            NativeCmd::QueueUri(uri) => match SpotifyUri::from_uri(&uri) {
                Ok(_) => {
                    let opts = LoadRequestOptions {
                        start_playing: true,
                        ..LoadRequestOptions::default()
                    };
                    spirc.load(LoadRequest::from_tracks(vec![uri], opts))
                }
                Err(err) => {
                    let _ = ev_tx.send(NativeEvent::Error(format!(
                        "Invalid Spotify URI '{}': {}",
                        uri, err
                    )));
                    return;
                }
            },
            NativeCmd::Pause => spirc.pause(),
            NativeCmd::Resume => spirc.play(),
            NativeCmd::Next => spirc.next(),
            NativeCmd::Prev => spirc.prev(),
            NativeCmd::SeekMs(position_ms) => spirc.set_position_ms(position_ms),
            NativeCmd::SetVolume(vol_pct) => spirc.set_volume(volume_u8_to_u16(vol_pct)),
            NativeCmd::SetShuffle(enabled) => spirc.shuffle(enabled),
            NativeCmd::SetRepeat(mode) => match mode {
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
            },
            NativeCmd::UpdateAccessToken(_) | NativeCmd::Shutdown => Ok(()),
        };

        if let Err(err) = res {
            let _ = ev_tx.send(NativeEvent::Error(format!(
                "Spotify Connect command failed: {}",
                err
            )));
        }
    }

    fn forward_player_event(
        ev: PlayerEvent,
        is_playing: &mut bool,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) {
        match ev {
            PlayerEvent::TrackChanged { audio_item } => {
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
            PlayerEvent::Playing { position_ms, .. } => {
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
                let _ = ev_tx.send(NativeEvent::Error(format!(
                    "Track unavailable: {}",
                    uri_str
                )));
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
    use std::sync::mpsc;

    /// Stub handle when built without `native-playback` (compatible with `rustc 1.63.0`).
    pub struct NativePlayerHandle {
        ev_rx: mpsc::Receiver<NativeEvent>,
    }

    impl NativePlayerHandle {
        pub fn start(_access_token: String, _device_name: String, _device_id: String) -> Self {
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

    #[cfg(not(feature = "native-playback"))]
    #[test]
    fn stub_handle_reports_unsupported_and_never_panics() {
        assert!(!NativePlayerHandle::is_supported());
        let handle = NativePlayerHandle::start(
            "token".to_string(),
            "LG webOS TV".to_string(),
            "device-1".to_string(),
        );
        handle.send(NativeCmd::PlayUri(
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT".to_string(),
        ));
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
        sink.stop().expect("sink stop should succeed");
    }
}
