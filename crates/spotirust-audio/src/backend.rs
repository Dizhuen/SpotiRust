//! Core audio quality enum, `AudioBackend` trait, and deterministic `HeadlessAudioBackend`.

use spotirust_core::error::{Error, Result};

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

    /// Feeds decoded PCM/ES bytes to the backend, returning bytes accepted.
    fn feed_pcm(&mut self, _pcm: &[u8]) -> Result<usize> {
        Ok(0)
    }

    /// Immediately discards queued PCM / stream buffers (called on seek to prevent stale audio bleed).
    fn flush_buffers(&mut self) {}

    /// Returns `true` while the backend is opening the audio output device so stall detection waits.
    fn is_opening_device(&self) -> bool {
        false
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
    fn flush_buffers(&mut self) {
        (**self).flush_buffers()
    }
    fn is_opening_device(&self) -> bool {
        (**self).is_opening_device()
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
    pub playing: bool,
    pub position: u32,
    pub volume: f32,
    pub stalled: bool,
    pub opening_device: bool,
    pub fail_next_load: bool,
    pub buffered_pcm: Vec<Vec<u8>>,
    pub fed_bytes: usize,
    pub flush_count: u64,
    pub load_count: u64,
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
            playing: false,
            position: 0,
            volume: 1.0,
            stalled: false,
            opening_device: false,
            fail_next_load: false,
            buffered_pcm: Vec::new(),
            fed_bytes: 0,
            flush_count: 0,
            load_count: 0,
        }
    }

    pub fn advance_ms(&mut self, delta_ms: u32) {
        if self.playing && !self.stalled && !self.opening_device {
            self.position = self.position.saturating_add(delta_ms);
        }
    }

    pub fn set_stalled(&mut self, stalled: bool) {
        self.stalled = stalled;
    }

    pub fn set_opening_device(&mut self, opening: bool) {
        self.opening_device = opening;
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
        self.buffered_pcm.clear();
        Ok(())
    }

    fn feed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        self.fed_bytes += pcm.len();
        self.buffered_pcm.push(pcm.to_vec());
        Ok(pcm.len())
    }

    fn flush_buffers(&mut self) {
        self.buffered_pcm.clear();
        self.flush_count += 1;
    }

    fn is_opening_device(&self) -> bool {
        self.opening_device
    }

    fn name(&self) -> &'static str {
        "headless-audio"
    }
}
