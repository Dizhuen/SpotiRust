//! `AudioEngine`: Gapless pre-buffer, immediate seek flush, 7-second stall detector
//! (for both playing and loading states) with exponential backoff recovery (`1s -> 2s -> 4s`, max 3),
//! anti-clipping ReplayGain normalization, and 60fps interpolated clock.

use crate::backend::{AudioBackend, AudioQuality};
use spotirust_core::error::Result;
use std::collections::VecDeque;

/// Spotifast stall threshold: 7 seconds without playback progress triggers recovery.
pub const STALL_THRESHOLD_MS: u64 = 7_000;
/// Maximum automatic recovery attempts before emitting `AudioEvent::RecoveryFailed`.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEvent {
    /// Stream stopped advancing for >= 7000ms while playing or loading (and not opening device).
    Stalled { position_ms: u32, attempt: u32 },
    /// Automatic stream recovery reloaded and resumed the track at `position_ms`.
    RecoveryStarted { position_ms: u32, attempt: u32 },
    /// Recovery exhausted `MAX_RECOVERY_ATTEMPTS` (3 attempts) without progress.
    RecoveryFailed { position_ms: u32, attempts: u32 },
    /// Playback resumed advancing after a stall.
    Recovered,
    /// Seamless gapless handoff to the pre-buffered next track.
    GaplessTransition { url: String },
    /// Current track reached its duration with no gapless next track queued.
    TrackEnded,
    /// Recoverable backend error (e.g. gapless next-track load failure).
    Error(String),
}

/// Computes ReplayGain linear scale factor from `track_gain_db` and sample `peak`.
pub fn compute_replay_gain(track_gain_db: f32, peak: f32, normalize_enabled: bool) -> f32 {
    if !normalize_enabled || !track_gain_db.is_finite() {
        return 1.0;
    }
    let mut linear = 10.0_f32.powf(track_gain_db / 20.0);
    if !linear.is_finite() || linear < 0.0 {
        return 1.0;
    }
    if peak.is_finite() && peak > 0.0 {
        let max_safe = 1.0 / peak;
        if linear > max_safe {
            linear = max_safe;
        }
    } else if linear > 4.0 {
        linear = 4.0;
    }
    linear
}

/// High-level SpotiRust audio engine wrapping any `AudioBackend`.
pub struct AudioEngine<B: AudioBackend> {
    backend: B,
    pub quality: AudioQuality,
    pub next_track_url: Option<String>,
    pub next_track_duration_ms: u32,
    pub normalize_enabled: bool,
    current_url: Option<String>,
    duration_ms: u32,
    playing: bool,
    loading: bool,
    user_volume: f32,
    track_gain_db: f32,
    track_peak: f32,
    pcm_queue: VecDeque<Vec<u8>>,
    seek_flush_count: u64,
    // 7-second stall detector + exponential backoff state
    last_progress_ms: u32,
    last_advance_epoch_ms: u64,
    stalled: bool,
    recovery_attempts: u32,
    next_recovery_epoch_ms: u64,
    recovery_exhausted: bool,
    // Smooth 60fps interpolated playback clock anchor
    anchor_position_ms: u32,
    anchor_epoch_ms: u64,
}

impl<B: AudioBackend> AudioEngine<B> {
    pub fn new(backend: B, quality: AudioQuality) -> Self {
        Self {
            backend,
            quality,
            next_track_url: None,
            next_track_duration_ms: 0,
            normalize_enabled: true,
            current_url: None,
            duration_ms: 0,
            playing: false,
            loading: false,
            user_volume: 1.0,
            track_gain_db: 0.0,
            track_peak: 1.0,
            pcm_queue: VecDeque::new(),
            seek_flush_count: 0,
            last_progress_ms: 0,
            last_advance_epoch_ms: 0,
            stalled: false,
            recovery_attempts: 0,
            next_recovery_epoch_ms: 0,
            recovery_exhausted: false,
            anchor_position_ms: 0,
            anchor_epoch_ms: 0,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn current_url(&self) -> Option<&str> {
        self.current_url.as_deref()
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn is_stalled(&self) -> bool {
        self.stalled
    }

    pub fn seek_flush_count(&self) -> u64 {
        self.seek_flush_count
    }

    pub fn queued_pcm_chunks(&self) -> usize {
        self.pcm_queue.len()
    }

    pub fn push_pcm_buffer(&mut self, chunk: Vec<u8>) {
        self.pcm_queue.push_back(chunk);
    }

    /// Drains up to `max_chunks` queued PCM buffers into the backend.
    pub fn drain_pcm_to_backend(&mut self, max_chunks: usize) -> Result<usize> {
        let mut drained = 0usize;
        while drained < max_chunks {
            if let Some(chunk) = self.pcm_queue.pop_front() {
                self.backend.feed_pcm(&chunk)?;
                drained += 1;
            } else {
                break;
            }
        }
        Ok(drained)
    }

    /// Discards queued PCM buffers and flushes the backend pipeline immediately.
    pub fn flush_buffers(&mut self) {
        self.pcm_queue.clear();
        self.backend.flush_buffers();
    }

    /// Marks the engine as actively loading/buffering a stream (monitored by the 7s stall detector).
    pub fn begin_loading(&mut self, url: &str, duration_ms: u32, now_ms: u64) {
        self.current_url = Some(url.to_string());
        self.duration_ms = duration_ms;
        self.loading = true;
        self.playing = false;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.last_progress_ms = 0;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = 0;
        self.anchor_epoch_ms = now_ms;
    }

    pub fn preload_next(&mut self, url: Option<String>, duration_ms: u32) {
        self.next_track_url = url;
        self.next_track_duration_ms = duration_ms;
    }

    pub fn load_track(&mut self, url: &str, duration_ms: u32, now_ms: u64) -> Result<()> {
        self.flush_buffers();
        self.backend.load_stream(url, self.quality)?;
        self.current_url = Some(url.to_string());
        self.duration_ms = duration_ms;
        self.playing = false;
        self.loading = false;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.last_progress_ms = 0;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = 0;
        self.anchor_epoch_ms = now_ms;
        self.apply_effective_volume()?;
        Ok(())
    }

    pub fn play(&mut self, now_ms: u64) -> Result<()> {
        self.backend.play()?;
        let pos = self.backend.position_ms();
        self.playing = true;
        self.loading = false;
        self.last_progress_ms = pos;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = pos;
        self.anchor_epoch_ms = now_ms;
        Ok(())
    }

    pub fn pause(&mut self, now_ms: u64) -> Result<()> {
        let pos = self.interpolated_position_ms(now_ms);
        self.backend.pause()?;
        self.playing = false;
        self.loading = false;
        self.anchor_position_ms = pos;
        self.anchor_epoch_ms = now_ms;
        self.last_progress_ms = self.backend.position_ms();
        self.last_advance_epoch_ms = now_ms;
        Ok(())
    }

    pub fn seek_ms(&mut self, position_ms: u32, now_ms: u64) -> Result<()> {
        let clamped = if self.duration_ms > 0 {
            position_ms.min(self.duration_ms)
        } else {
            position_ms
        };
        self.flush_buffers();
        self.seek_flush_count += 1;

        self.backend.seek_ms(clamped)?;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.last_progress_ms = clamped;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = clamped;
        self.anchor_epoch_ms = now_ms;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        self.flush_buffers();
        self.backend.stop()?;
        self.playing = false;
        self.loading = false;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.last_progress_ms = 0;
        self.anchor_position_ms = 0;
        Ok(())
    }

    pub fn set_volume(&mut self, volume: f32) -> Result<()> {
        self.user_volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.apply_effective_volume()
    }

    pub fn set_replay_gain(
        &mut self,
        track_gain_db: f32,
        peak: f32,
        normalize_enabled: bool,
    ) -> Result<()> {
        self.track_gain_db = track_gain_db;
        self.track_peak = peak;
        self.normalize_enabled = normalize_enabled;
        self.apply_effective_volume()
    }

    pub fn effective_volume(&self) -> f32 {
        let rg = compute_replay_gain(self.track_gain_db, self.track_peak, self.normalize_enabled);
        (self.user_volume * rg).clamp(0.0, 1.0)
    }

    fn apply_effective_volume(&mut self) -> Result<()> {
        let eff = self.effective_volume();
        self.backend.set_volume(eff)
    }

    pub fn interpolated_position_ms(&self, now_ms: u64) -> u32 {
        if !self.playing || self.stalled {
            return self.anchor_position_ms;
        }
        let elapsed = now_ms.saturating_sub(self.anchor_epoch_ms) as u32;
        let raw = self.anchor_position_ms.saturating_add(elapsed);
        if self.duration_ms > 0 {
            raw.min(self.duration_ms)
        } else {
            raw
        }
    }

    /// Advances engine supervision at `now_ms`:
    /// - Monitors both `playing` and `loading` states for 7s stalls
    /// - Applies exponential backoff (`1s -> 2s -> 4s`) capped at `MAX_RECOVERY_ATTEMPTS = 3`
    /// - Executes gapless handoff resetting ReplayGain metadata, emitting `Error + TrackEnded` on failure
    pub fn tick(&mut self, now_ms: u64) -> Vec<AudioEvent> {
        let mut events = Vec::new();
        let pos = self.backend.position_ms();

        if !self.playing && !self.loading {
            self.last_progress_ms = pos;
            self.last_advance_epoch_ms = now_ms;
            return events;
        }

        // Check gapless handoff / end-of-track when playing
        if self.playing && self.duration_ms > 0 && pos >= self.duration_ms {
            if let Some(next_url) = self.next_track_url.take() {
                let next_dur = self.next_track_duration_ms;
                self.next_track_duration_ms = 0;
                self.flush_buffers();
                // Reset ReplayGain metadata for the incoming track before applying volume
                self.track_gain_db = 0.0;
                self.track_peak = 1.0;

                match self.backend.load_stream(&next_url, self.quality) {
                    Ok(()) => match self.backend.play() {
                        Ok(()) => {
                            self.current_url = Some(next_url.clone());
                            self.duration_ms = next_dur;
                            self.loading = false;
                            self.stalled = false;
                            self.recovery_attempts = 0;
                            self.next_recovery_epoch_ms = 0;
                            self.recovery_exhausted = false;
                            self.last_progress_ms = 0;
                            self.last_advance_epoch_ms = now_ms;
                            self.anchor_position_ms = 0;
                            self.anchor_epoch_ms = now_ms;
                            let _ = self.apply_effective_volume();
                            events.push(AudioEvent::GaplessTransition { url: next_url });
                            return events;
                        }
                        Err(e) => {
                            self.playing = false;
                            events.push(AudioEvent::Error(e.to_string()));
                            events.push(AudioEvent::TrackEnded);
                            return events;
                        }
                    },
                    Err(e) => {
                        self.playing = false;
                        events.push(AudioEvent::Error(e.to_string()));
                        events.push(AudioEvent::TrackEnded);
                        return events;
                    }
                }
            } else {
                self.playing = false;
                self.anchor_position_ms = self.duration_ms;
                self.anchor_epoch_ms = now_ms;
                events.push(AudioEvent::TrackEnded);
                return events;
            }
        }

        if pos != self.last_progress_ms {
            self.last_progress_ms = pos;
            self.last_advance_epoch_ms = now_ms;
            self.anchor_position_ms = pos;
            self.anchor_epoch_ms = now_ms;
            self.loading = false;
            if self.stalled {
                self.stalled = false;
                self.recovery_attempts = 0;
                self.next_recovery_epoch_ms = 0;
                self.recovery_exhausted = false;
                events.push(AudioEvent::Recovered);
            }
            return events;
        }

        if self.backend.is_opening_device() || self.recovery_exhausted {
            if self.backend.is_opening_device() {
                self.last_advance_epoch_ms = now_ms;
            }
            return events;
        }

        let quiet_ms = now_ms.saturating_sub(self.last_advance_epoch_ms);
        let is_stalled_now = quiet_ms >= STALL_THRESHOLD_MS || self.backend.is_stalled();
        if !is_stalled_now {
            return events;
        }

        if now_ms < self.next_recovery_epoch_ms {
            return events;
        }

        if self.recovery_attempts >= MAX_RECOVERY_ATTEMPTS {
            self.stalled = true;
            self.playing = false;
            self.loading = false;
            self.recovery_exhausted = true;
            events.push(AudioEvent::RecoveryFailed {
                position_ms: pos,
                attempts: self.recovery_attempts,
            });
            return events;
        }

        self.stalled = true;
        self.recovery_attempts += 1;
        let attempt = self.recovery_attempts;
        // Exponential backoff before next attempt: 1s -> 2s -> 4s
        let backoff_ms = 1_000u64 << (attempt - 1);
        self.next_recovery_epoch_ms = now_ms.saturating_add(backoff_ms);

        events.push(AudioEvent::Stalled {
            position_ms: pos,
            attempt,
        });

        if let Some(url) = self.current_url.clone() {
            self.flush_buffers();
            if self.backend.load_stream(&url, self.quality).is_ok()
                && self.backend.seek_ms(pos).is_ok()
                && self.backend.play().is_ok()
            {
                let _ = self.apply_effective_volume();
                self.last_progress_ms = pos;
                self.anchor_position_ms = pos;
                self.anchor_epoch_ms = now_ms;
                events.push(AudioEvent::RecoveryStarted {
                    position_ms: pos,
                    attempt,
                });
            }
        }

        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HeadlessAudioBackend;
    use crate::webos::{WebOsAudioBackend, WebOsPipelineKind};

    #[test]
    fn test_seek_flush_and_drain_pcm_to_backend() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine.load_track("https://audio.example/t1.ogg", 180_000, 1_000).unwrap();
        engine.play(1_000).unwrap();

        engine.push_pcm_buffer(vec![1, 2, 3, 4]);
        engine.push_pcm_buffer(vec![5, 6, 7, 8]);
        assert_eq!(engine.drain_pcm_to_backend(1).unwrap(), 1);
        assert_eq!(engine.queued_pcm_chunks(), 1);
        assert_eq!(engine.backend().fed_bytes, 4);

        engine.seek_ms(45_000, 2_000).unwrap();
        assert_eq!(engine.queued_pcm_chunks(), 0);
        assert_eq!(engine.backend().buffered_chunks(), 0);
        assert!(engine.seek_flush_count() >= 1);
        assert_eq!(engine.backend().position_ms(), 45_000);
    }

    #[test]
    fn test_stall_three_attempt_backoff_and_recovery_failed() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::Normal160);
        engine.load_track("https://audio.example/stall.ogg", 240_000, 10_000).unwrap();
        engine.play(10_000).unwrap();

        // Attempt 1 at t = 17_000 (7s quiet); next backoff = 1s (until 18_000)
        let ev1 = engine.tick(17_000);
        assert_eq!(
            ev1,
            vec![
                AudioEvent::Stalled { position_ms: 0, attempt: 1 },
                AudioEvent::RecoveryStarted { position_ms: 0, attempt: 1 },
            ]
        );
        // Must NOT spin during 1s backoff window
        assert!(engine.tick(17_500).is_empty());

        // Attempt 2 at t = 18_000; next backoff = 2s (until 20_000)
        let ev2 = engine.tick(18_000);
        assert_eq!(
            ev2,
            vec![
                AudioEvent::Stalled { position_ms: 0, attempt: 2 },
                AudioEvent::RecoveryStarted { position_ms: 0, attempt: 2 },
            ]
        );
        assert!(engine.tick(19_000).is_empty());

        // Attempt 3 at t = 20_000; next backoff = 4s (until 24_000)
        let ev3 = engine.tick(20_000);
        assert_eq!(
            ev3,
            vec![
                AudioEvent::Stalled { position_ms: 0, attempt: 3 },
                AudioEvent::RecoveryStarted { position_ms: 0, attempt: 3 },
            ]
        );
        assert!(engine.tick(23_000).is_empty());

        // After 3 failed attempts + 4s backoff -> RecoveryFailed
        let ev4 = engine.tick(24_000);
        assert_eq!(
            ev4,
            vec![AudioEvent::RecoveryFailed { position_ms: 0, attempts: 3 }]
        );
        assert!(!engine.is_playing());
        // No further spinning once exhausted
        assert!(engine.tick(30_000).is_empty());
    }

    #[test]
    fn test_loading_state_stall_detection() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::Low96);
        engine.begin_loading("https://audio.example/slow-open.ogg", 120_000, 1_000);
        assert!(engine.is_loading());
        assert!(!engine.is_playing());

        assert!(engine.tick(7_999).is_empty());
        let evs = engine.tick(8_000);
        assert_eq!(
            evs,
            vec![
                AudioEvent::Stalled { position_ms: 0, attempt: 1 },
                AudioEvent::RecoveryStarted { position_ms: 0, attempt: 1 },
            ]
        );
    }

    #[test]
    fn test_gapless_resets_replay_gain_and_handles_load_error() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine.load_track("https://audio.example/track1.ogg", 10_000, 1_000).unwrap();
        engine.set_replay_gain(-6.0, 0.9, true).unwrap();
        assert!(engine.effective_volume() < 0.6);

        engine.preload_next(Some("https://audio.example/track2.ogg".into()), 15_000);
        engine.play(1_000).unwrap();

        engine.backend_mut().advance_ms(10_000);
        let events = engine.tick(11_000);
        assert_eq!(
            events,
            vec![AudioEvent::GaplessTransition {
                url: "https://audio.example/track2.ogg".into(),
            }]
        );
        // ReplayGain must reset to 0 dB / peak 1.0 -> unity volume 1.0
        assert!((engine.effective_volume() - 1.0).abs() < 1e-6);

        // Next track fails to load -> emits Error + TrackEnded cleanly
        engine.preload_next(Some("https://audio.example/broken.ogg".into()), 15_000);
        engine.backend_mut().fail_next_load = true;
        engine.backend_mut().advance_ms(15_000);
        let fail_events = engine.tick(26_000);
        assert_eq!(fail_events.len(), 2);
        match &fail_events[0] {
            AudioEvent::Error(msg) => assert!(msg.contains("Simulated")),
            _ => panic!("expected AudioEvent::Error"),
        }
        assert_eq!(fail_events[1], AudioEvent::TrackEnded);
        assert!(!engine.is_playing());
    }

    #[test]
    fn test_replay_gain_anti_clipping() {
        assert!((compute_replay_gain(6.0, 0.9, false) - 1.0).abs() < 1e-6);
        let g_clip = compute_replay_gain(6.0, 0.8, true);
        assert!((g_clip - 1.25).abs() < 1e-5);
        assert!(g_clip * 0.8 <= 1.0 + 1e-6);
    }

    #[test]
    fn test_interpolated_60fps_clock() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine.load_track("https://audio.example/lyrics.ogg", 5_000, 100).unwrap();
        engine.play(100).unwrap();
        assert_eq!(engine.interpolated_position_ms(116), 16);
        assert_eq!(engine.interpolated_position_ms(1_100), 1_000);
        engine.pause(1_100).unwrap();
        assert_eq!(engine.interpolated_position_ms(5_000), 1_000);
    }

    #[test]
    fn test_webos_backend_hw_position_stall_and_pcm_volume_scaling() {
        let mut backend = WebOsAudioBackend::new("com.spotirust.app");
        assert!(
            backend.pipeline_kind() == WebOsPipelineKind::DesktopFallback
                || backend.pipeline_kind() == WebOsPipelineKind::NdlDirectMedia
                || backend.pipeline_kind() == WebOsPipelineKind::StarfishMediaApis
        );
        backend
            .load_stream("https://audio.example/webos.ogg", AudioQuality::High320)
            .unwrap();
        backend.play().unwrap();

        // Hardware position must NOT advance on wall-clock alone without fed PCM/callbacks
        let pos0 = backend.position_ms();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(backend.position_ms(), pos0);

        // Feeding PCM with 0.5 volume scales s16le samples and advances hw_position_ms
        backend.set_volume(0.5).unwrap();
        let sample_bytes = 1000i16.to_le_bytes();
        let mut pcm = Vec::with_capacity(1764);
        for _ in 0..(1764 / 2) {
            pcm.extend_from_slice(&sample_bytes);
        }
        backend.feed_pcm(&pcm).unwrap();
        assert!(backend.position_ms() >= 10);
        let first_sample = i16::from_le_bytes([
            backend.last_pcm_bytes()[0],
            backend.last_pcm_bytes()[1],
        ]);
        assert_eq!(first_sample, 500);

        backend.seek_ms(12_345).unwrap();
        assert_eq!(backend.position_ms(), 12_345);
        backend.stop().unwrap();
    }
}
