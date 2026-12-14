//! Core audio quality enum, `AudioBackend` trait, and deterministic `HeadlessAudioBackend`.

use spotirust_core::error::{Error, Result};

/// Default PCM sample rate in Hz (Spotify native 44.1 kHz stereo s16le).
pub const DEFAULT_BACKEND_SAMPLE_RATE_HZ: u32 = 44_100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioQuality {
    Low96,
    Normal160,
    High320,
}

impl Default for AudioQuality {
    fn default() -> Self {
        AudioQuality::High320
    }
}

impl AudioQuality {
    pub fn bitrate_kbps(self) -> u16 {
        match self {
            AudioQuality::Low96 => 96,
            AudioQuality::Normal160 => 160,
            AudioQuality::High320 => 320,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            AudioQuality::Low96 => "low",
            AudioQuality::Normal160 => "normal",
            AudioQuality::High320 => "high",
        }
    }

    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" | "96" => AudioQuality::Low96,
            "normal" | "160" => AudioQuality::Normal160,
            _ => AudioQuality::High320,
        }
    }
}

/// Pluggable audio output pipeline trait.
pub trait AudioBackend: Send {
    fn load_stream(&mut self, url: &str, quality: AudioQuality) -> Result<()>;
    fn play(&mut self) -> Result<()>;
    fn pause(&mut self) -> Result<()>;
    fn seek_ms(&mut self, position_ms: u32) -> Result<()>;
    fn set_volume(&mut self, volume: f32) -> Result<()>;
    fn position_ms(&self) -> u32;
    fn is_stalled(&self) -> bool;
    fn stop(&mut self) -> Result<()>;

    /// Feeds raw decoded PCM/ES bytes directly to the backend, returning bytes accepted.
    /// Backends that apply software volume scaling may scale samples on this standalone path.
    fn feed_pcm(&mut self, _pcm: &[u8]) -> Result<usize> {
        Ok(0)
    }

    /// Feeds PCM bytes that have ALREADY been processed by `AudioEngine`'s DSP pipeline
    /// (ReplayGain/normalisation, soft-knee limiter, smooth volume ramp, fade envelope).
    /// Implementations MUST NOT apply volume scaling a second time on this path.
    fn feed_processed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        self.feed_pcm(pcm)
    }

    /// Returns `true` when the backend applies software volume scaling inside `feed_pcm`
    /// (so `AudioEngine` avoids double-scaling when driving the DSP pipeline).
    fn applies_software_volume(&self) -> bool {
        false
    }

    /// Updates the PCM sample rate (e.g. 44100 or 48000 Hz) for accurate timing and hardware setup.
    fn set_sample_rate(&mut self, _sample_rate: u32) -> Result<()> {
        Ok(())
    }

    /// Returns the active PCM sample rate in Hz.
    fn sample_rate(&self) -> u32 {
        DEFAULT_BACKEND_SAMPLE_RATE_HZ
    }

    /// Immediately discards queued PCM / stream buffers (called on seek to prevent stale audio bleed).
    fn flush_buffers(&mut self) {}

    /// Returns `true` while the backend is opening the audio output device so stall detection waits.
    fn is_opening_device(&self) -> bool {
        false
    }

    /// Returns `true` when the hardware pipeline reported end-of-stream (e.g. Starfish EOS).
    fn is_ended(&self) -> bool {
        false
    }

    /// Called when the application loses foreground/audio focus (e.g. LG webOS backgrounding).
    fn on_focus_lost(&mut self) -> Result<()> {
        Ok(())
    }

    /// Called when the application regains foreground/audio focus.
    fn on_focus_gained(&mut self) -> Result<()> {
        Ok(())
    }

    /// Attempts to recover the underlying audio pipeline after an error, EOS, or resource release.
    fn recover_pipeline(&mut self) -> Result<()> {
        Ok(())
    }

    /// Human-readable backend identifier for diagnostics.
    fn name(&self) -> &'static str {
        "audio-backend"
    }
}

impl AudioBackend for Box<dyn AudioBackend> {
    fn load_stream(&mut self, url: &str, quality: AudioQuality) -> Result<()> {
        (**self).load_stream(url, quality)
    }
    fn play(&mut self) -> Result<()> {
        (**self).play()
    }
    fn pause(&mut self) -> Result<()> {
        (**self).pause()
    }
    fn seek_ms(&mut self, position_ms: u32) -> Result<()> {
        (**self).seek_ms(position_ms)
    }
    fn set_volume(&mut self, volume: f32) -> Result<()> {
        (**self).set_volume(volume)
    }
    fn position_ms(&self) -> u32 {
        (**self).position_ms()
    }
    fn is_stalled(&self) -> bool {
        (**self).is_stalled()
    }
    fn stop(&mut self) -> Result<()> {
        (**self).stop()
    }
    fn feed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        (**self).feed_pcm(pcm)
    }
    fn feed_processed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        (**self).feed_processed_pcm(pcm)
    }
    fn applies_software_volume(&self) -> bool {
        (**self).applies_software_volume()
    }
    fn set_sample_rate(&mut self, sample_rate: u32) -> Result<()> {
        (**self).set_sample_rate(sample_rate)
    }
    fn sample_rate(&self) -> u32 {
        (**self).sample_rate()
    }
    fn flush_buffers(&mut self) {
        (**self).flush_buffers()
    }
    fn is_opening_device(&self) -> bool {
        (**self).is_opening_device()
    }
    fn is_ended(&self) -> bool {
        (**self).is_ended()
    }
    fn on_focus_lost(&mut self) -> Result<()> {
        (**self).on_focus_lost()
    }
    fn on_focus_gained(&mut self) -> Result<()> {
        (**self).on_focus_gained()
    }
    fn recover_pipeline(&mut self) -> Result<()> {
        (**self).recover_pipeline()
    }
    fn name(&self) -> &'static str {
        (**self).name()
    }
}

/// Deterministic, software-clocked audio backend for `--self-test`, CI, and desktop verification.
#[derive(Debug, Clone)]
pub struct HeadlessAudioBackend {
    pub current_url: Option<String>,
    pub quality: AudioQuality,
    pub sample_rate: u32,
    pub playing: bool,
    pub position: u32,
    pub volume: f32,
    pub stalled: bool,
    pub opening_device: bool,
    pub ended: bool,
    pub focus_lost: bool,
    pub buffered_pcm: Vec<Vec<u8>>,
    pub fed_bytes: usize,
    pub flush_count: u64,
    pub load_count: u64,
    pub recover_count: u64,
    #[cfg(test)]
    pub fail_next_load: bool,
    #[cfg(test)]
    pub fail_next_feed: bool,
    #[cfg(test)]
    pub max_feed_chunk_bytes: Option<usize>,
}

impl Default for HeadlessAudioBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadlessAudioBackend {
    pub fn new() -> Self {
        Self {
            current_url: None,
            quality: AudioQuality::High320,
            sample_rate: DEFAULT_BACKEND_SAMPLE_RATE_HZ,
            playing: false,
            position: 0,
            volume: 1.0,
            stalled: false,
            opening_device: false,
            ended: false,
            focus_lost: false,
            buffered_pcm: Vec::new(),
            fed_bytes: 0,
            flush_count: 0,
            load_count: 0,
            recover_count: 0,
            #[cfg(test)]
            fail_next_load: false,
            #[cfg(test)]
            fail_next_feed: false,
            #[cfg(test)]
            max_feed_chunk_bytes: None,
        }
    }

    pub fn advance_ms(&mut self, delta_ms: u32) {
        if self.playing && !self.stalled && !self.opening_device && !self.focus_lost {
            self.position = self.position.saturating_add(delta_ms);
        }
    }

    pub fn set_stalled(&mut self, stalled: bool) {
        self.stalled = stalled;
    }

    pub fn set_opening_device(&mut self, opening: bool) {
        self.opening_device = opening;
    }

    pub fn set_ended(&mut self, ended: bool) {
        self.ended = ended;
    }

    pub fn push_pcm_chunk(&mut self, chunk: Vec<u8>) {
        self.buffered_pcm.push(chunk);
    }

    pub fn buffered_chunks(&self) -> usize {
        self.buffered_pcm.len()
    }
}

impl AudioBackend for HeadlessAudioBackend {
    fn load_stream(&mut self, url: &str, quality: AudioQuality) -> Result<()> {
        #[cfg(test)]
        if self.fail_next_load {
            self.fail_next_load = false;
            return Err(Error::Audio("Simulated load_stream failure".into()));
        }
        if url.trim().is_empty() {
            return Err(Error::InvalidInput("Stream URL cannot be empty".into()));
        }
        self.buffered_pcm.clear();
        self.current_url = Some(url.to_string());
        self.quality = quality;
        self.position = 0;
        self.stalled = false;
        self.ended = false;
        self.load_count += 1;
        Ok(())
    }

    fn play(&mut self) -> Result<()> {
        if self.current_url.is_none() {
            return Err(Error::Audio("No stream loaded".into()));
        }
        self.playing = true;
        Ok(())
    }

    fn pause(&mut self) -> Result<()> {
        self.playing = false;
        Ok(())
    }

    fn seek_ms(&mut self, position_ms: u32) -> Result<()> {
        self.flush_buffers();
        self.position = position_ms;
        self.stalled = false;
        self.ended = false;
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) -> Result<()> {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.volume = clamped;
        Ok(())
    }

    fn position_ms(&self) -> u32 {
        self.position
    }

    fn is_stalled(&self) -> bool {
        self.stalled
    }

    fn stop(&mut self) -> Result<()> {
        self.playing = false;
        self.position = 0;
        self.stalled = false;
        self.ended = false;
        self.buffered_pcm.clear();
        Ok(())
    }

    fn feed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        #[cfg(test)]
        if self.fail_next_feed {
            self.fail_next_feed = false;
            return Err(Error::Audio("Simulated feed_pcm failure".into()));
        }
        #[cfg(test)]
        let accept = match self.max_feed_chunk_bytes {
            Some(limit) => pcm.len().min(limit),
            None => pcm.len(),
        };
        #[cfg(not(test))]
        let accept = pcm.len();

        if accept > 0 {
            self.fed_bytes += accept;
            self.buffered_pcm.push(pcm[..accept].to_vec());
        }
        Ok(accept)
    }

    fn set_sample_rate(&mut self, sample_rate: u32) -> Result<()> {
        if sample_rate < 8_000 {
            return Err(Error::InvalidInput("Sample rate must be >= 8000 Hz".into()));
        }
        self.sample_rate = sample_rate;
        Ok(())
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn flush_buffers(&mut self) {
        self.buffered_pcm.clear();
        self.flush_count += 1;
    }

    fn is_opening_device(&self) -> bool {
        self.opening_device
    }

    fn is_ended(&self) -> bool {
        self.ended
    }

    fn on_focus_lost(&mut self) -> Result<()> {
        self.focus_lost = true;
        self.playing = false;
        Ok(())
    }

    fn on_focus_gained(&mut self) -> Result<()> {
        self.focus_lost = false;
        Ok(())
    }

    fn recover_pipeline(&mut self) -> Result<()> {
        self.stalled = false;
        self.ended = false;
        self.recover_count += 1;
        Ok(())
    }

    fn name(&self) -> &'static str {
        "headless-audio"
    }
}
