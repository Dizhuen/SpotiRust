//! `AudioEngine`: Bounded PCM ring buffer with watermarks and underrun/rebuffer recovery,
//! zero-allocation backpressure-safe drain, look-ahead soft-knee stereo limiter (`spotifast`),
//! smooth per-frame volume ramping & click-free seek/transport fade envelopes, ReplayGain +
//! pre-gain normalization (`librespot`), true PCM gapless preloading & transition, 44.1/48 kHz
//! sample-rate support, 7-second stall detector with exponential backoff (`1s -> 2s -> 4s`,
//! max 3), and 60fps interpolated clock.

use crate::backend::{AudioBackend, AudioQuality, DEFAULT_BACKEND_SAMPLE_RATE_HZ};
use spotirust_core::error::Result;

/// Spotifast stall threshold: 7 seconds without playback progress triggers recovery.
pub const STALL_THRESHOLD_MS: u64 = 7_000;
/// Maximum automatic recovery attempts before emitting `AudioEvent::RecoveryFailed`.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 3;
/// Librespot preload lead time: request next track preload 30 s before end of track.
pub const PRELOAD_NEXT_TRACK_BEFORE_END_MS: u32 = 30_000;

/// Default PCM sample rate (44.1 kHz stereo s16le = 176,400 bytes/sec).
pub const DEFAULT_SAMPLE_RATE_HZ: u32 = DEFAULT_BACKEND_SAMPLE_RATE_HZ;
/// Stereo 16-bit PCM bytes per frame (2 channels * 2 bytes).
pub const PCM_FRAME_BYTES: usize = 4;
/// Default smooth volume ramp duration in milliseconds (`spotifast`: 30 ms).
pub const DEFAULT_VOLUME_RAMP_MS: u32 = 30;
/// Default seek/interrupt fade duration in milliseconds (short click-free ramp).
pub const DEFAULT_SEEK_FADE_MS: u32 = 15;
/// Pre-allocated scratch buffer capacity for zero-allocation steady-state PCM draining (~185 ms @ 44.1 kHz).
const DEFAULT_DRAIN_SCRATCH_BYTES: usize = 32_768;

// Soft-knee look-ahead limiter constants (aligned with `spotifast/src/limiter.rs`).
const LIMITER_THRESHOLD_DB: f64 = -1.0;
const LIMITER_KNEE_DB: f64 = 2.0;
const LIMITER_ATTACK_MS: f64 = 1.5;
const LIMITER_RELEASE_MS: f64 = 100.0;
const LIMITER_LOOKAHEAD_MS: f64 = 8.0;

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
    /// Ring buffer ran dry during active playback; engine entered rebuffering until prebuffer watermark.
    Underrun { position_ms: u32, underrun_count: u64 },
    /// Ring buffer refilled to prebuffer watermark after an underrun.
    RebufferComplete { buffered_bytes: usize },
    /// Current track is within `PRELOAD_NEXT_TRACK_BEFORE_END_MS` of completion; caller should preload next track.
    TimeToPreloadNextTrack { remaining_ms: u32 },
    /// Seamless gapless handoff to the pre-buffered next track.
    GaplessTransition { url: String },
    /// Current track reached its duration or hardware EOS with no gapless next track queued.
    TrackEnded,
    /// Recoverable backend error (e.g. gapless next-track load failure).
    Error(String),
}

// ============================================================================
// Bounded PCM Ring Buffer with Watermarks & Underrun/Rebuffer Recovery
// ============================================================================

/// Watermark configuration (in bytes) for [`PcmRingBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferWatermarks {
    /// Minimum bytes required before starting playback or leaving `UnderrunRebuffering`.
    pub prebuffer_bytes: usize,
    /// Threshold below which `needs_refill()` signals the producer to fetch/decode more data.
    pub low_water_bytes: usize,
    /// Threshold at or above which `is_high_water()` applies backpressure to the producer.
    pub high_water_bytes: usize,
    /// Hard bounded capacity of the circular buffer in bytes.
    pub capacity_bytes: usize,
}

impl Default for BufferWatermarks {
    fn default() -> Self {
        Self::for_sample_rate(DEFAULT_SAMPLE_RATE_HZ)
    }
}

impl BufferWatermarks {
    /// Computes frame-aligned watermarks for the given stereo s16le sample rate (e.g. 44,100 or 48,000 Hz):
    /// - prebuffer: 200 ms (`spotifast` QUEUE_AHEAD)
    /// - low_water: 100 ms
    /// - high_water: 2400 ms
    /// - capacity: 3000 ms
    pub fn for_sample_rate(sample_rate_hz: u32) -> Self {
        let sr = sample_rate_hz.max(8_000) as u64;
        let ms_to_bytes = |ms: u64| -> usize {
            let frames = ((sr * ms) / 1_000).max(1) as usize;
            frames * PCM_FRAME_BYTES
        };
        Self {
            prebuffer_bytes: ms_to_bytes(200),
            low_water_bytes: ms_to_bytes(100),
            high_water_bytes: ms_to_bytes(2_400),
            capacity_bytes: ms_to_bytes(3_000),
        }
    }

    /// Sanitizes watermarks so `low_water <= prebuffer <= high_water <= capacity` and `capacity >= 4`.
    pub fn sanitized(self) -> Self {
        let cap = self.capacity_bytes.max(PCM_FRAME_BYTES);
        let high = self.high_water_bytes.min(cap).max(PCM_FRAME_BYTES);
        let pre = self.prebuffer_bytes.min(high).max(PCM_FRAME_BYTES);
        let low = self.low_water_bytes.min(pre);
        Self {
            prebuffer_bytes: pre,
            low_water_bytes: low,
            high_water_bytes: high,
            capacity_bytes: cap,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferState {
    /// Initial fill before playback starts draining.
    Prebuffering,
    /// Steady-state playback between low-water and high-water marks.
    Playing,
    /// Playing, but below low-water mark (producer should refill urgently).
    LowWater,
    /// At or above high-water mark (producer should pause/throttle decoding).
    HighWater,
    /// Buffer ran dry during playback; draining is paused until `prebuffer_bytes` is reached again.
    UnderrunRebuffering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackPull {
    /// Popped `bytes` into the caller's slice (with `rebuffer_completed` set if this ended an underrun).
    Data {
        bytes: usize,
        rebuffer_completed: bool,
    },
    /// Still waiting for `prebuffer_bytes` before starting/resuming playback.
    Buffering,
    /// Buffer ran dry mid-stream and transitioned to `UnderrunRebuffering`.
    Underrun { underrun_count: u64 },
    /// Buffer is empty and producer marked end-of-stream.
    EndOfStream,
}

/// Safe, pre-allocated, bounded circular byte buffer with watermark supervision.
/// Zero heap allocations occur in `push` or `pop_into` after construction.
pub struct PcmRingBuffer {
    buf: Vec<u8>,
    read_pos: usize,
    write_pos: usize,
    len: usize,
    watermarks: BufferWatermarks,
    state: BufferState,
    underrun_count: u64,
    eos: bool,
}

impl PcmRingBuffer {
    pub fn new(watermarks: BufferWatermarks) -> Self {
        let wm = watermarks.sanitized();
        Self {
            buf: vec![0u8; wm.capacity_bytes],
            read_pos: 0,
            write_pos: 0,
            len: 0,
            watermarks: wm,
            state: BufferState::Prebuffering,
            underrun_count: 0,
            eos: false,
        }
    }

    pub fn watermarks(&self) -> BufferWatermarks {
        self.watermarks
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn free_space(&self) -> usize {
        self.buf.len().saturating_sub(self.len)
    }

    pub fn fill_ratio(&self) -> f32 {
        if self.buf.is_empty() {
            0.0
        } else {
            self.len as f32 / self.buf.len() as f32
        }
    }

    pub fn state(&self) -> BufferState {
        self.state
    }

    pub fn underrun_count(&self) -> u64 {
        self.underrun_count
    }

    pub fn is_eos(&self) -> bool {
        self.eos
    }

    pub fn mark_eos(&mut self) {
        self.eos = true;
    }

    /// Clears the EOS marker without flushing buffered audio or re-entering `Prebuffering`,
    /// enabling continuous gapless PCM playback into the next track.
    pub fn clear_eos_for_gapless(&mut self) {
        self.eos = false;
        if self.state != BufferState::Prebuffering && self.state != BufferState::UnderrunRebuffering
        {
            self.refresh_state_after_push();
        }
    }

    pub fn is_prebuffered(&self) -> bool {
        self.len >= self.watermarks.prebuffer_bytes || (self.eos && self.len > 0)
    }

    pub fn needs_refill(&self) -> bool {
        !self.eos && self.len <= self.watermarks.low_water_bytes
    }

    pub fn is_high_water(&self) -> bool {
        self.len >= self.watermarks.high_water_bytes
    }

    /// Writes as many bytes as fit without overwriting unread data. Returns bytes written.
    pub fn push(&mut self, data: &[u8]) -> usize {
        let cap = self.buf.len();
        let to_write = data.len().min(self.free_space());
        if to_write == 0 {
            return 0;
        }
        let first = to_write.min(cap - self.write_pos);
        self.buf[self.write_pos..self.write_pos + first].copy_from_slice(&data[..first]);
        let second = to_write - first;
        if second > 0 {
            self.buf[..second].copy_from_slice(&data[first..to_write]);
        }
        let next_write = self.write_pos + to_write;
        self.write_pos = if next_write >= cap {
            next_write - cap
        } else {
            next_write
        };
        self.len += to_write;
        self.refresh_state_after_push();
        to_write
    }

    /// Reads up to `dst.len()` bytes directly without watermark gating.
    pub fn pop_into(&mut self, dst: &mut [u8]) -> usize {
        let cap = self.buf.len();
        let to_read = dst.len().min(self.len);
        if to_read == 0 {
            return 0;
        }
        let first = to_read.min(cap - self.read_pos);
        dst[..first].copy_from_slice(&self.buf[self.read_pos..self.read_pos + first]);
        let second = to_read - first;
        if second > 0 {
            dst[first..to_read].copy_from_slice(&self.buf[..second]);
        }
        let next_read = self.read_pos + to_read;
        self.read_pos = if next_read >= cap {
            next_read - cap
        } else {
            next_read
        };
        self.len -= to_read;
        self.refresh_state_after_pop();
        to_read
    }

    /// Watermark-aware pull for active playback:
    /// - Holds in `Prebuffering` / `UnderrunRebuffering` until `prebuffer_bytes` (or EOS) is ready.
    /// - Detects underrun when buffer runs dry before EOS and requires rebuffering to `prebuffer_bytes`.
    pub fn pull_for_playback(&mut self, dst: &mut [u8]) -> PlaybackPull {
        if dst.is_empty() {
            return PlaybackPull::Data {
                bytes: 0,
                rebuffer_completed: false,
            };
        }

        let was_rebuffering = self.state == BufferState::UnderrunRebuffering;
        if self.state == BufferState::Prebuffering || was_rebuffering {
            if !self.is_prebuffered() {
                if self.eos && self.len == 0 {
                    return PlaybackPull::EndOfStream;
                }
                return PlaybackPull::Buffering;
            }
            self.state = BufferState::Playing;
        }

        if self.len == 0 {
            if self.eos {
                return PlaybackPull::EndOfStream;
            }
            self.underrun_count += 1;
            self.state = BufferState::UnderrunRebuffering;
            return PlaybackPull::Underrun {
                underrun_count: self.underrun_count,
            };
        }

        let n = self.pop_into(dst);
        PlaybackPull::Data {
            bytes: n,
            rebuffer_completed: was_rebuffering,
        }
    }

    /// Discards all buffered audio and returns to `Prebuffering` (preserves `underrun_count`).
    pub fn clear(&mut self) {
        self.read_pos = 0;
        self.write_pos = 0;
        self.len = 0;
        self.eos = false;
        self.state = BufferState::Prebuffering;
    }

    fn refresh_state_after_push(&mut self) {
        match self.state {
            BufferState::Prebuffering | BufferState::UnderrunRebuffering => {
                // Transition happens cleanly on `pull_for_playback` so callers observe `RebufferComplete`.
            }
            BufferState::Playing | BufferState::LowWater | BufferState::HighWater => {
                if self.len >= self.watermarks.high_water_bytes {
                    self.state = BufferState::HighWater;
                } else if self.len <= self.watermarks.low_water_bytes {
                    self.state = BufferState::LowWater;
                } else {
                    self.state = BufferState::Playing;
                }
            }
        }
    }

    fn refresh_state_after_pop(&mut self) {
        if self.state == BufferState::Prebuffering || self.state == BufferState::UnderrunRebuffering
        {
            return;
        }
        if self.len >= self.watermarks.high_water_bytes {
            self.state = BufferState::HighWater;
        } else if self.len <= self.watermarks.low_water_bytes {
            self.state = BufferState::LowWater;
        } else {
            self.state = BufferState::Playing;
        }
    }
}

// ============================================================================
// ReplayGain + Pre-Gain + Basic / Dynamic Normalization (`librespot` parity)
// ============================================================================

#[inline]
pub fn db_to_ratio(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

#[inline]
pub fn ratio_to_db(ratio: f64) -> f64 {
    20.0 * ratio.max(1e-12).log10()
}

/// ReplayGain metadata for both track and album scopes (`librespot::NormalisationData`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalisationData {
    pub track_gain_db: f64,
    pub track_peak: f64,
    pub album_gain_db: f64,
    pub album_peak: f64,
}

impl Default for NormalisationData {
    fn default() -> Self {
        Self {
            track_gain_db: 0.0,
            track_peak: 1.0,
            album_gain_db: 0.0,
            album_peak: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalisationType {
    Track,
    Album,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalisationMethod {
    /// ReplayGain 1.0/2.0 peak-safe gain: `min(10^((gain + pregain)/20), 1.0 / peak).min(1.0)`.
    Basic,
    /// Allows positive gain above 0 dBFS, relying on [`SoftKneeLimiter`] for peak limiting.
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalisationConfig {
    pub enabled: bool,
    pub norm_type: NormalisationType,
    pub method: NormalisationMethod,
    pub pregain_db: f64,
    pub auto_as_album: bool,
}

impl Default for NormalisationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            norm_type: NormalisationType::Track,
            method: NormalisationMethod::Basic,
            pregain_db: 0.0,
            auto_as_album: false,
        }
    }
}

/// Computes the ReplayGain linear factor following `librespot/playback/src/player.rs`.
pub fn compute_normalisation_factor(cfg: &NormalisationConfig, data: NormalisationData) -> f64 {
    if !cfg.enabled {
        return 1.0;
    }
    let use_album = match cfg.norm_type {
        NormalisationType::Album => true,
        NormalisationType::Track => false,
        NormalisationType::Auto => cfg.auto_as_album,
    };
    let (gain_db, peak) = if use_album {
        (data.album_gain_db, data.album_peak)
    } else {
        (data.track_gain_db, data.track_peak)
    };
    if !gain_db.is_finite() {
        return 1.0;
    }
    let pregain = if cfg.pregain_db.is_finite() {
        cfg.pregain_db
    } else {
        0.0
    };
    let desired = db_to_ratio(gain_db + pregain);
    if !desired.is_finite() || desired <= 0.0 {
        return 1.0;
    }
    match cfg.method {
        NormalisationMethod::Basic => {
            let peak_capped = if peak.is_finite() && peak > 0.0 {
                desired.min(1.0 / peak)
            } else {
                desired
            };
            // Basic normalisation never exceeds 0 dBFS (1.0)
            peak_capped.min(1.0)
        }
        NormalisationMethod::Dynamic => {
            // Dynamic normalisation permits boost into the look-ahead soft-knee limiter,
            // capped at +18 dB (8.0x) to prevent runaway amplification on corrupt tags.
            desired.min(8.0)
        }
    }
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

// ============================================================================
// Look-Ahead Soft-Knee Stereo Limiter (`spotifast/src/limiter.rs` parity)
// ============================================================================

fn limiter_coeff(ms: f64, sample_rate: f64) -> f64 {
    if ms <= 0.0 || sample_rate <= 0.0 {
        return 1.0;
    }
    1.0 - (-1.0 / (ms / 1000.0 * sample_rate)).exp()
}

fn soft_knee_reduction_db(over_db: f64) -> f64 {
    if over_db <= -LIMITER_KNEE_DB / 2.0 {
        0.0
    } else if over_db >= LIMITER_KNEE_DB / 2.0 {
        over_db
    } else {
        let above = over_db + LIMITER_KNEE_DB / 2.0;
        above * above / (2.0 * LIMITER_KNEE_DB)
    }
}

/// Look-ahead soft-knee stereo-linked limiter ported from `spotifast/src/limiter.rs`.
/// - Stereo-linked peak detection preserves stereo imaging.
/// - Quadratic soft knee (`-2 dBFS` onset to `-1 dBFS` threshold).
/// - Fast attack (1.5 ms) / slow release (100 ms) with 8 ms look-ahead delay line.
/// - Zero allocations during `process_f64` / `process_s16le`.
pub struct SoftKneeLimiter {
    gain: f64,
    attack: f64,
    release: f64,
    /// Fixed-length circular look-ahead delay line (zero heap alloc, no VecDeque wrap overhead).
    held: Vec<[f64; 2]>,
    cursor: usize,
}

impl SoftKneeLimiter {
    pub fn new(sample_rate: f64) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            DEFAULT_SAMPLE_RATE_HZ as f64
        };
        let lookahead = ((LIMITER_LOOKAHEAD_MS / 1000.0 * sr).round() as usize).max(1);
        Self {
            gain: 1.0,
            attack: limiter_coeff(LIMITER_ATTACK_MS, sr),
            release: limiter_coeff(LIMITER_RELEASE_MS, sr),
            held: vec![[0.0; 2]; lookahead],
            cursor: 0,
        }
    }

    pub fn gain(&self) -> f64 {
        self.gain
    }

    pub fn lookahead_frames(&self) -> usize {
        self.held.len()
    }

    /// Resets gain and zeros the look-ahead delay line without heap allocation (called on seek/flush).
    pub fn reset(&mut self) {
        self.gain = 1.0;
        self.cursor = 0;
        for frame in self.held.iter_mut() {
            *frame = [0.0; 2];
        }
    }

    /// Processes interleaved stereo `f64` frames in-place, limiting output to `±full_scale`.
    /// Fast-paths frames below knee onset (`-2 dBFS`) to avoid per-sample `log10()`/`powf()`.
    pub fn process_f64(&mut self, frames: &mut [f64], full_scale: f64) {
        if !(full_scale.is_finite() && full_scale > 0.0) {
            return;
        }
        let threshold_db = ratio_to_db(full_scale) + LIMITER_THRESHOLD_DB;
        let knee_onset_linear =
            full_scale * db_to_ratio(LIMITER_THRESHOLD_DB - LIMITER_KNEE_DB * 0.5);
        let ceiling = full_scale;
        let held_len = self.held.len();
        let mut cursor = self.cursor;
        let mut gain = self.gain;
        let attack = self.attack;
        let release = self.release;

        for frame in frames.chunks_mut(2) {
            let l = frame[0];
            let r = if frame.len() > 1 { frame[1] } else { 0.0 };
            let peak = l.abs().max(r.abs());
            if peak <= knee_onset_linear {
                if gain < 1.0 {
                    gain += (1.0 - gain) * release;
                    if 1.0 - gain < 1e-12 {
                        gain = 1.0;
                    }
                }
            } else {
                let target =
                    db_to_ratio(-soft_knee_reduction_db(ratio_to_db(peak) - threshold_db));
                let coeff = if target < gain { attack } else { release };
                gain += (target - gain) * coeff;
            }

            let due = self.held[cursor];
            self.held[cursor] = [l, r];
            cursor += 1;
            if cursor == held_len {
                cursor = 0;
            }

            frame[0] = (due[0] * gain).clamp(-ceiling, ceiling);
            if frame.len() > 1 {
                frame[1] = (due[1] * gain).clamp(-ceiling, ceiling);
            }
        }
        self.cursor = cursor;
        self.gain = gain;
    }

    /// Processes interleaved stereo s16le PCM bytes in-place with pre-gain `pre_scale`.
    /// Fast-paths frames below knee onset (`-2 dBFS`) to avoid per-sample `log10()`/`powf()`.
    pub fn process_s16le(&mut self, pcm: &mut [u8], pre_scale: f64, full_scale: f64) {
        if !(full_scale.is_finite() && full_scale > 0.0) {
            return;
        }
        let gain_in = if pre_scale.is_finite() && pre_scale >= 0.0 {
            pre_scale
        } else {
            1.0
        };
        let threshold_db = ratio_to_db(full_scale) + LIMITER_THRESHOLD_DB;
        let knee_onset_linear =
            full_scale * db_to_ratio(LIMITER_THRESHOLD_DB - LIMITER_KNEE_DB * 0.5);
        let ceiling = full_scale;
        let held_len = self.held.len();
        let mut cursor = self.cursor;
        let mut gain = self.gain;
        let attack = self.attack;
        let release = self.release;
        let scale_in = gain_in * (1.0 / 32768.0);

        for frame in pcm.chunks_exact_mut(4) {
            let l = (i16::from_le_bytes([frame[0], frame[1]]) as f64) * scale_in;
            let r = (i16::from_le_bytes([frame[2], frame[3]]) as f64) * scale_in;
            let peak = l.abs().max(r.abs());
            if peak <= knee_onset_linear {
                if gain < 1.0 {
                    gain += (1.0 - gain) * release;
                    if 1.0 - gain < 1e-12 {
                        gain = 1.0;
                    }
                }
            } else {
                let target =
                    db_to_ratio(-soft_knee_reduction_db(ratio_to_db(peak) - threshold_db));
                let coeff = if target < gain { attack } else { release };
                gain += (target - gain) * coeff;
            }

            let due = self.held[cursor];
            self.held[cursor] = [l, r];
            cursor += 1;
            if cursor == held_len {
                cursor = 0;
            }

            let out_l = (due[0] * gain).clamp(-ceiling, ceiling);
            let out_r = (due[1] * gain).clamp(-ceiling, ceiling);
            let s_l = (out_l * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            let s_r = (out_r * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            let lb = s_l.to_le_bytes();
            let rb = s_r.to_le_bytes();
            frame[0] = lb[0];
            frame[1] = lb[1];
            frame[2] = rb[0];
            frame[3] = rb[1];
        }
        self.cursor = cursor;
        self.gain = gain;
    }
}

// ============================================================================
// Smooth Volume Ramp & Click-Free Seek/Transport Fade Envelope (`spotifast`)
// ============================================================================

fn duration_ms_to_frames(sample_rate: u32, ms: u32) -> u32 {
    ((sample_rate as u64 * ms as u64) / 1_000).max(1) as u32
}

/// Stereo-linked linear per-frame volume ramp (30 ms default) that eliminates clicks
/// on volume slider changes and supports mid-ramp retargeting without discontinuity.
#[derive(Debug, Clone)]
pub struct VolumeRamp {
    current: f32,
    target: f32,
    step: f32,
    remaining_frames: u32,
    ramp_frames: u32,
}

impl VolumeRamp {
    pub fn new(sample_rate: u32, ramp_ms: u32, initial_gain: f32) -> Self {
        let clamped = if initial_gain.is_finite() {
            initial_gain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            current: clamped,
            target: clamped,
            step: 0.0,
            remaining_frames: 0,
            ramp_frames: duration_ms_to_frames(sample_rate, ramp_ms),
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32, ramp_ms: u32) {
        self.ramp_frames = duration_ms_to_frames(sample_rate, ramp_ms);
        if self.remaining_frames > self.ramp_frames {
            self.remaining_frames = self.ramp_frames;
            self.step = (self.target - self.current) / (self.remaining_frames as f32);
        }
    }

    pub fn current(&self) -> f32 {
        self.current
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    pub fn is_ramping(&self) -> bool {
        self.remaining_frames > 0
    }

    /// Snaps immediately to `gain` (used only before first audio or while stopped).
    pub fn snap(&mut self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.current = clamped;
        self.target = clamped;
        self.step = 0.0;
        self.remaining_frames = 0;
    }

    /// Starts a smooth linear ramp from the current gain toward `target`.
    pub fn set_target(&mut self, target: f32) {
        let clamped = if target.is_finite() {
            target.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if (clamped - self.target).abs() > 1e-6 {
            self.target = clamped;
            self.remaining_frames = self.ramp_frames;
            self.step = (self.target - self.current) / (self.remaining_frames as f32);
        }
    }

    /// Returns this frame's gain, advancing one frame toward `target` (zero per-frame division).
    #[inline]
    pub fn next_gain(&mut self) -> f32 {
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

    /// Applies stereo-linked smooth volume ramp to interleaved s16le PCM bytes in-place.
    /// Uses unity bypass, zero-fill mute, and Q15 integer scaling when not actively ramping.
    pub fn apply_s16le(&mut self, pcm: &mut [u8]) {
        if self.remaining_frames == 0 {
            if (self.current - 1.0).abs() < 1e-6 {
                return;
            }
            if self.current <= 1e-6 {
                pcm.fill(0);
                return;
            }
            // Steady-state Q15 fixed-point integer gain (zero float conversions on ARMv7).
            let g_q15 = (self.current * 32_768.0).round() as i32;
            for pair in pcm.chunks_exact_mut(2) {
                let s = i16::from_le_bytes([pair[0], pair[1]]) as i32;
                let scaled = ((s * g_q15 + 16_384) >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                let b = scaled.to_le_bytes();
                pair[0] = b[0];
                pair[1] = b[1];
            }
            return;
        }
        for frame in pcm.chunks_exact_mut(4) {
            let gain = self.next_gain();
            let l = i16::from_le_bytes([frame[0], frame[1]]);
            let r = i16::from_le_bytes([frame[2], frame[3]]);
            let sl = ((l as f32) * gain)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            let sr = ((r as f32) * gain)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            let lb = sl.to_le_bytes();
            let rb = sr.to_le_bytes();
            frame[0] = lb[0];
            frame[1] = lb[1];
            frame[2] = rb[0];
            frame[3] = rb[1];
        }
    }
}

/// Short fade-in / fade-out envelope for click-free seek flushes and transport transitions.
#[derive(Debug, Clone)]
pub struct FadeEnvelope {
    level: f32,
    target: f32,
    step: f32,
    full_step: f32,
}

impl FadeEnvelope {
    pub fn open(sample_rate: u32, fade_ms: u32) -> Self {
        let frames = duration_ms_to_frames(sample_rate, fade_ms);
        let full_step = 1.0 / (frames as f32);
        Self {
            level: 1.0,
            target: 1.0,
            step: full_step,
            full_step,
        }
    }

    pub fn closed(sample_rate: u32, fade_ms: u32) -> Self {
        let frames = duration_ms_to_frames(sample_rate, fade_ms);
        let full_step = 1.0 / (frames as f32);
        Self {
            level: 0.0,
            target: 0.0,
            step: full_step,
            full_step,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32, fade_ms: u32) {
        let frames = duration_ms_to_frames(sample_rate, fade_ms);
        self.full_step = 1.0 / (frames as f32);
        self.step = self.full_step;
    }

    pub fn fade_in(&mut self) {
        self.step = self.full_step;
        self.target = 1.0;
    }

    pub fn fade_out(&mut self) {
        self.step = self.full_step;
        self.target = 0.0;
    }

    /// Fades out over `frames` (or the nominal fade length if `frames` is larger).
    pub fn fade_out_over(&mut self, frames: u32) {
        let custom_step = 1.0 / (frames.max(1) as f32);
        self.step = if custom_step > self.full_step {
            custom_step
        } else {
            self.full_step
        };
        self.target = 0.0;
    }

    pub fn close(&mut self) {
        self.step = self.full_step;
        self.target = 0.0;
        self.level = 0.0;
    }

    pub fn is_silent(&self) -> bool {
        self.level <= 0.0
    }

    pub fn is_open(&self) -> bool {
        (self.level - 1.0).abs() < 1e-6 && (self.target - 1.0).abs() < 1e-6
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    #[inline]
    pub fn next_gain(&mut self) -> f32 {
        let gain = self.level;
        if self.level < self.target {
            self.level = (self.level + self.step).min(self.target);
        } else if self.level > self.target {
            self.level = (self.level - self.step).max(self.target);
        }
        gain
    }

    pub fn apply_s16le(&mut self, pcm: &mut [u8]) {
        if self.is_open() {
            return;
        }
        if self.level <= 0.0 && self.target <= 0.0 {
            pcm.fill(0);
            return;
        }
        for frame in pcm.chunks_exact_mut(4) {
            let gain = self.next_gain();
            let l = i16::from_le_bytes([frame[0], frame[1]]);
            let r = i16::from_le_bytes([frame[2], frame[3]]);
            let sl = ((l as f32) * gain)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            let sr = ((r as f32) * gain)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            let lb = sl.to_le_bytes();
            let rb = sr.to_le_bytes();
            frame[0] = lb[0];
            frame[1] = lb[1];
            frame[2] = rb[0];
            frame[3] = rb[1];
        }
    }
}

// ============================================================================
// High-Level AudioEngine
// ============================================================================

/// High-level SpotiRust audio engine wrapping any `AudioBackend`.
pub struct AudioEngine<B: AudioBackend> {
    backend: B,
    pub quality: AudioQuality,
    sample_rate: u32,
    /// Set once decoded PCM is pushed into the ring buffer.
    /// In PCM mode, all ReplayGain / limiter / volume / fade DSP runs ONCE inside
    /// `AudioEngine::process_pcm_s16le`, while backend volume stays at unity (1.0).
    /// In compressed URL-stream mode (`pcm_mode == false`), backend applies `effective_volume()`.
    pcm_mode: bool,
    pub next_track_url: Option<String>,
    pub next_track_duration_ms: u32,
    next_track_normalisation: Option<NormalisationData>,
    suggested_preload_next: bool,
    pub normalize_enabled: bool,
    normalisation_config: NormalisationConfig,
    normalisation_data: NormalisationData,
    current_url: Option<String>,
    duration_ms: u32,
    /// Backend position (ms) at which the current track began during continuous PCM gapless playback.
    track_start_offset_ms: u32,
    playing: bool,
    resume_after_focus: bool,
    loading: bool,
    user_volume: f32,
    track_gain_db: f32,
    track_peak: f32,
    // Bounded ring buffer with watermarks + zero-allocation pre-allocated drain scratch
    // and backpressure-safe pending processed tail (`drain_scratch[pending_offset..pending_len]`)
    ring_buffer: PcmRingBuffer,
    drain_scratch: Vec<u8>,
    pending_offset: usize,
    pending_len: usize,
    // DSP chain: look-ahead soft-knee limiter, smooth volume ramp, click-free seek envelope
    limiter: SoftKneeLimiter,
    volume_ramp: VolumeRamp,
    seek_envelope: FadeEnvelope,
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
        Self::with_sample_rate(backend, quality, DEFAULT_SAMPLE_RATE_HZ)
    }

    pub fn with_sample_rate(backend: B, quality: AudioQuality, sample_rate_hz: u32) -> Self {
        let sr = sample_rate_hz.max(8_000);
        Self::with_watermarks_and_sample_rate(
            backend,
            quality,
            BufferWatermarks::for_sample_rate(sr),
            sr,
        )
    }

    pub fn with_watermarks(backend: B, quality: AudioQuality, watermarks: BufferWatermarks) -> Self {
        Self::with_watermarks_and_sample_rate(backend, quality, watermarks, DEFAULT_SAMPLE_RATE_HZ)
    }

    pub fn with_watermarks_and_sample_rate(
        mut backend: B,
        quality: AudioQuality,
        watermarks: BufferWatermarks,
        sample_rate_hz: u32,
    ) -> Self {
        let sr = sample_rate_hz.max(8_000);
        let _ = backend.set_sample_rate(sr);
        Self {
            backend,
            quality,
            sample_rate: sr,
            pcm_mode: false,
            next_track_url: None,
            next_track_duration_ms: 0,
            next_track_normalisation: None,
            suggested_preload_next: false,
            normalize_enabled: true,
            normalisation_config: NormalisationConfig::default(),
            normalisation_data: NormalisationData::default(),
            current_url: None,
            duration_ms: 0,
            track_start_offset_ms: 0,
            playing: false,
            resume_after_focus: false,
            loading: false,
            user_volume: 1.0,
            track_gain_db: 0.0,
            track_peak: 1.0,
            ring_buffer: PcmRingBuffer::new(watermarks),
            drain_scratch: vec![0u8; DEFAULT_DRAIN_SCRATCH_BYTES],
            pending_offset: 0,
            pending_len: 0,
            limiter: SoftKneeLimiter::new(sr as f64),
            volume_ramp: VolumeRamp::new(sr, DEFAULT_VOLUME_RAMP_MS, 1.0),
            seek_envelope: FadeEnvelope::open(sr, DEFAULT_SEEK_FADE_MS),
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

    /// Returns playback position (ms) relative to the start of the current track,
    /// compensating for continuous backend clocks across gapless PCM transitions.
    pub fn current_track_position_ms(&self) -> u32 {
        self.backend
            .position_ms()
            .saturating_sub(self.track_start_offset_ms)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Reconfigures PCM sample rate (e.g. 44,100 Hz or 48,000 Hz) across limiter,
    /// volume ramp, fade envelope, and backend without losing current volume targets.
    pub fn set_sample_rate(&mut self, sample_rate_hz: u32) {
        let sr = sample_rate_hz.max(8_000);
        if sr == self.sample_rate {
            return;
        }
        self.sample_rate = sr;
        self.limiter = SoftKneeLimiter::new(sr as f64);
        self.volume_ramp
            .set_sample_rate(sr, DEFAULT_VOLUME_RAMP_MS);
        self.seek_envelope
            .set_sample_rate(sr, DEFAULT_SEEK_FADE_MS);
        let _ = self.backend.set_sample_rate(sr);
    }

    pub fn is_pcm_mode(&self) -> bool {
        self.pcm_mode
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

    pub fn ring_buffer(&self) -> &PcmRingBuffer {
        &self.ring_buffer
    }

    pub fn pending_pcm_bytes(&self) -> usize {
        self.pending_len.saturating_sub(self.pending_offset)
    }

    pub fn queued_pcm_bytes(&self) -> usize {
        self.ring_buffer.len() + self.pending_pcm_bytes()
    }

    pub fn buffer_state(&self) -> BufferState {
        self.ring_buffer.state()
    }

    pub fn underrun_count(&self) -> u64 {
        self.ring_buffer.underrun_count()
    }

    pub fn needs_refill(&self) -> bool {
        self.ring_buffer.needs_refill()
    }

    pub fn is_high_water(&self) -> bool {
        self.ring_buffer.is_high_water()
    }

    pub fn limiter(&self) -> &SoftKneeLimiter {
        &self.limiter
    }

    pub fn volume_ramp(&self) -> &VolumeRamp {
        &self.volume_ramp
    }

    pub fn seek_envelope(&self) -> &FadeEnvelope {
        &self.seek_envelope
    }

    /// Pushes decoded PCM bytes into the bounded watermark ring buffer.
    /// Switches the engine into PCM DSP mode (ensuring single-pass volume/ReplayGain scaling)
    /// and returns the number of bytes accepted (respecting `capacity_bytes` backpressure).
    pub fn push_pcm_ring(&mut self, pcm: &[u8]) -> usize {
        if !self.pcm_mode {
            self.pcm_mode = true;
            // In PCM mode the engine's DSP chain handles ReplayGain + limiter + volume ramp
            // exactly once; keep backend hardware/software volume at unity (1.0) to prevent
            // double scaling.
            let _ = self.backend.set_volume(1.0);
        }
        self.ring_buffer.push(pcm)
    }

    /// Marks that the producer has finished decoding all bytes of the current track.
    pub fn mark_stream_eos(&mut self) {
        self.ring_buffer.mark_eos();
    }

    /// Runs the full in-engine DSP chain on interleaved stereo s16le PCM bytes ONCE:
    /// ReplayGain/Normalisation -> Look-ahead Soft-Knee Limiter -> Smooth Volume Ramp -> Seek/Transport Fade.
    pub fn process_pcm_s16le(&mut self, pcm: &mut [u8]) {
        let norm_gain = self.normalisation_factor();
        self.limiter.process_s16le(pcm, norm_gain, 1.0);
        self.volume_ramp.apply_s16le(pcm);
        self.seek_envelope.apply_s16le(pcm);
    }

    /// Pulls up to `max_bytes` (aligned to 4-byte stereo frames) from the bounded ring buffer,
    /// runs DSP processing ONCE (normalisation, soft-knee limiter, smooth volume ramp, seek fade),
    /// and feeds it to the backend via `feed_processed_pcm`.
    ///
    /// - Zero heap allocations in steady state (reuses pre-allocated `drain_scratch`).
    /// - Backpressure-safe: if the backend accepts fewer bytes than provided (`fed < bytes`) or
    ///   returns an error, the already-processed unsent tail is retained in `drain_scratch` and
    ///   retried on the next call WITHOUT losing bytes and WITHOUT re-running DSP.
    /// - Performs true gapless metadata/ReplayGain handoff on `PlaybackPull::EndOfStream` when
    ///   a next track is preloaded, without flushing or tearing down the PCM pipeline.
    pub fn drain_ring_to_backend(
        &mut self,
        max_bytes: usize,
    ) -> Result<(usize, Vec<AudioEvent>)> {
        let mut events = Vec::new();
        let aligned = max_bytes - (max_bytes % PCM_FRAME_BYTES);
        if aligned == 0 {
            return Ok((0, events));
        }

        // 1. Flush any unsent already-processed tail first (no re-running DSP, no lost bytes).
        if self.pending_offset < self.pending_len {
            let avail = self.pending_len - self.pending_offset;
            let to_send = avail.min(aligned);
            let fed = self
                .backend
                .feed_processed_pcm(&self.drain_scratch[self.pending_offset..self.pending_offset + to_send])?;
            self.pending_offset = (self.pending_offset + fed).min(self.pending_len);
            if self.pending_offset >= self.pending_len {
                self.pending_offset = 0;
                self.pending_len = 0;
            }
            return Ok((fed, events));
        }

        // 2. Ensure scratch capacity (no allocation in steady state for aligned <= DEFAULT_DRAIN_SCRATCH_BYTES).
        if aligned > self.drain_scratch.len() {
            self.drain_scratch.resize(aligned, 0);
        }

        match self
            .ring_buffer
            .pull_for_playback(&mut self.drain_scratch[..aligned])
        {
            PlaybackPull::Data {
                bytes,
                rebuffer_completed,
            } => {
                if rebuffer_completed {
                    events.push(AudioEvent::RebufferComplete {
                        buffered_bytes: self.ring_buffer.len() + bytes,
                    });
                }
                if bytes == 0 {
                    return Ok((0, events));
                }
                // Run DSP exactly once on the freshly pulled slice.
                let norm_gain = self.normalisation_factor();
                {
                    let slice = &mut self.drain_scratch[..bytes];
                    self.limiter.process_s16le(slice, norm_gain, 1.0);
                    self.volume_ramp.apply_s16le(slice);
                    self.seek_envelope.apply_s16le(slice);
                }

                match self
                    .backend
                    .feed_processed_pcm(&self.drain_scratch[..bytes])
                {
                    Ok(fed) => {
                        if fed < bytes {
                            // Retain unsent tail for retry without re-running DSP.
                            self.pending_offset = fed;
                            self.pending_len = bytes;
                        }
                        Ok((fed, events))
                    }
                    Err(e) => {
                        // Preserve full processed slice so a subsequent retry loses zero bytes.
                        self.pending_offset = 0;
                        self.pending_len = bytes;
                        Err(e)
                    }
                }
            }
            PlaybackPull::Buffering => Ok((0, events)),
            PlaybackPull::Underrun { underrun_count } => {
                events.push(AudioEvent::Underrun {
                    position_ms: self.current_track_position_ms(),
                    underrun_count,
                });
                Ok((0, events))
            }
            PlaybackPull::EndOfStream => {
                if let Some(next_url) = self.next_track_url.take() {
                    let next_dur = self.next_track_duration_ms;
                    self.next_track_duration_ms = 0;
                    let next_norm = self.next_track_normalisation.take();
                    let ev = self.transition_gapless_pcm(
                        next_url,
                        next_dur,
                        next_norm,
                        self.anchor_epoch_ms,
                    );
                    events.push(ev);
                }
                Ok((0, events))
            }
        }
    }

    /// Performs a true gapless handoff in PCM mode: switches track metadata and ReplayGain
    /// normalisation smoothly WITHOUT flushing buffers, resetting the limiter, or tearing down
    /// the audio pipeline.
    fn transition_gapless_pcm(
        &mut self,
        next_url: String,
        next_dur: u32,
        next_norm: Option<NormalisationData>,
        now_ms: u64,
    ) -> AudioEvent {
        self.ring_buffer.clear_eos_for_gapless();
        let incoming_norm = next_norm.unwrap_or_default();
        self.normalisation_data = incoming_norm;
        self.track_gain_db = incoming_norm.track_gain_db as f32;
        self.track_peak = incoming_norm.track_peak as f32;
        self.current_url = Some(next_url.clone());
        self.duration_ms = next_dur;
        self.suggested_preload_next = false;
        self.loading = false;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.track_start_offset_ms = self.backend.position_ms();
        self.last_progress_ms = 0;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = 0;
        self.anchor_epoch_ms = now_ms;
        AudioEvent::GaplessTransition { url: next_url }
    }

    /// Feeds a short click-free fade-out tail (up to `DEFAULT_SEEK_FADE_MS`) in PCM mode
    /// before pausing or losing audio focus, then closes the envelope so resume fades in cleanly.
    fn drain_fade_out_tail(&mut self) {
        if !self.pcm_mode || !self.playing {
            self.seek_envelope.close();
            return;
        }
        let fade_frames = duration_ms_to_frames(self.sample_rate, DEFAULT_SEEK_FADE_MS) as usize;
        let max_fade_bytes = (fade_frames * PCM_FRAME_BYTES).min(self.drain_scratch.len());

        if self.pending_offset < self.pending_len {
            // Pending tail is already DSP-processed; apply only the fade-out envelope.
            let avail = (self.pending_len - self.pending_offset).min(max_fade_bytes);
            let aligned = avail - (avail % PCM_FRAME_BYTES);
            if aligned >= PCM_FRAME_BYTES {
                let start = self.pending_offset;
                let end = start + aligned;
                self.seek_envelope
                    .fade_out_over((aligned / PCM_FRAME_BYTES) as u32);
                self.seek_envelope
                    .apply_s16le(&mut self.drain_scratch[start..end]);
                if let Ok(fed) = self.backend.feed_processed_pcm(&self.drain_scratch[start..end]) {
                    self.pending_offset = (start + fed).min(self.pending_len);
                    if self.pending_offset >= self.pending_len {
                        self.pending_offset = 0;
                        self.pending_len = 0;
                    }
                }
            }
        } else if !self.ring_buffer.is_empty() && max_fade_bytes >= PCM_FRAME_BYTES {
            let pulled = self
                .ring_buffer
                .pop_into(&mut self.drain_scratch[..max_fade_bytes]);
            let aligned = pulled - (pulled % PCM_FRAME_BYTES);
            if aligned >= PCM_FRAME_BYTES {
                self.seek_envelope
                    .fade_out_over((aligned / PCM_FRAME_BYTES) as u32);
                let norm_gain = self.normalisation_factor();
                {
                    let slice = &mut self.drain_scratch[..aligned];
                    self.limiter.process_s16le(slice, norm_gain, 1.0);
                    self.volume_ramp.apply_s16le(slice);
                    self.seek_envelope.apply_s16le(slice);
                }
                let _ = self
                    .backend
                    .feed_processed_pcm(&self.drain_scratch[..aligned]);
            }
        }

        self.seek_envelope.close();
    }

    /// Discards queued PCM buffers, resets the look-ahead limiter delay line,
    /// and flushes the backend pipeline immediately.
    pub fn flush_buffers(&mut self) {
        self.pending_offset = 0;
        self.pending_len = 0;
        self.ring_buffer.clear();
        self.limiter.reset();
        self.backend.flush_buffers();
    }

    /// Marks the engine as actively loading/buffering a stream (monitored by the 7s stall detector).
    pub fn begin_loading(&mut self, url: &str, duration_ms: u32, now_ms: u64) {
        self.current_url = Some(url.to_string());
        self.duration_ms = duration_ms;
        self.track_start_offset_ms = 0;
        self.suggested_preload_next = false;
        self.loading = true;
        self.playing = false;
        self.resume_after_focus = false;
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
        self.next_track_normalisation = None;
    }

    /// Preloads the next track together with its ReplayGain metadata for seamless loudness transition.
    pub fn preload_next_with_normalisation(
        &mut self,
        url: Option<String>,
        duration_ms: u32,
        normalisation: Option<NormalisationData>,
    ) {
        self.next_track_url = url;
        self.next_track_duration_ms = duration_ms;
        self.next_track_normalisation = normalisation;
    }

    pub fn load_track(&mut self, url: &str, duration_ms: u32, now_ms: u64) -> Result<()> {
        self.pcm_mode = false;
        self.flush_buffers();
        self.backend.set_sample_rate(self.sample_rate)?;
        self.backend.load_stream(url, self.quality)?;
        self.current_url = Some(url.to_string());
        self.duration_ms = duration_ms;
        self.track_start_offset_ms = 0;
        self.suggested_preload_next = false;
        self.playing = false;
        self.resume_after_focus = false;
        self.loading = false;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.last_progress_ms = 0;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = 0;
        self.anchor_epoch_ms = now_ms;
        self.seek_envelope.close();
        self.seek_envelope.fade_in();
        self.volume_ramp.snap(self.user_volume);
        self.apply_effective_volume()?;
        Ok(())
    }

    pub fn play(&mut self, now_ms: u64) -> Result<()> {
        self.backend.play()?;
        let pos = self.current_track_position_ms();
        self.playing = true;
        self.resume_after_focus = false;
        self.loading = false;
        self.seek_envelope.fade_in();
        self.last_progress_ms = pos;
        self.last_advance_epoch_ms = now_ms;
        self.anchor_position_ms = pos;
        self.anchor_epoch_ms = now_ms;
        Ok(())
    }

    pub fn pause(&mut self, now_ms: u64) -> Result<()> {
        let pos = self.interpolated_position_ms(now_ms);
        self.drain_fade_out_tail();
        self.backend.pause()?;
        self.playing = false;
        self.resume_after_focus = false;
        self.loading = false;
        self.anchor_position_ms = pos;
        self.anchor_epoch_ms = now_ms;
        self.last_progress_ms = self.current_track_position_ms();
        self.last_advance_epoch_ms = now_ms;
        Ok(())
    }

    /// Seeks immediately with click-free flush:
    /// discards stale PCM & limiter look-ahead history, flushes the backend,
    /// and arms a short fade-in ramp for the first post-seek frames.
    pub fn seek_ms(&mut self, position_ms: u32, now_ms: u64) -> Result<()> {
        let clamped = if self.duration_ms > 0 {
            position_ms.min(self.duration_ms)
        } else {
            position_ms
        };
        self.flush_buffers();
        self.seek_flush_count += 1;
        // Close envelope to 0 and ramp smoothly up on the first post-seek PCM frames
        // to eliminate DC step clicks across the seek discontinuity.
        self.seek_envelope.close();
        self.seek_envelope.fade_in();

        self.backend.seek_ms(clamped)?;
        self.track_start_offset_ms = 0;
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
        self.seek_envelope.close();
        self.flush_buffers();
        self.backend.stop()?;
        self.track_start_offset_ms = 0;
        self.playing = false;
        self.resume_after_focus = false;
        self.loading = false;
        self.stalled = false;
        self.recovery_attempts = 0;
        self.next_recovery_epoch_ms = 0;
        self.recovery_exhausted = false;
        self.last_progress_ms = 0;
        self.anchor_position_ms = 0;
        Ok(())
    }

    pub fn on_focus_lost(&mut self, now_ms: u64) -> Result<()> {
        let pos = self.interpolated_position_ms(now_ms);
        let was_playing = self.playing;
        self.resume_after_focus = was_playing;
        self.drain_fade_out_tail();
        self.backend.on_focus_lost()?;
        self.playing = false;
        self.loading = false;
        self.anchor_position_ms = pos;
        self.anchor_epoch_ms = now_ms;
        self.last_progress_ms = self.current_track_position_ms();
        self.last_advance_epoch_ms = now_ms;
        Ok(())
    }

    pub fn on_focus_gained(&mut self, now_ms: u64) -> Result<()> {
        self.backend.on_focus_gained()?;
        let should_resume = self.resume_after_focus;
        self.resume_after_focus = false;
        if should_resume {
            self.play(now_ms)?;
        } else {
            self.seek_envelope.fade_in();
            self.last_advance_epoch_ms = now_ms;
            self.anchor_epoch_ms = now_ms;
        }
        Ok(())
    }

    pub fn set_volume(&mut self, volume: f32) -> Result<()> {
        self.user_volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.playing {
            self.volume_ramp.set_target(self.user_volume);
        } else {
            self.volume_ramp.snap(self.user_volume);
        }
        self.apply_effective_volume()
    }

    pub fn set_normalisation_config(&mut self, cfg: NormalisationConfig) -> Result<()> {
        self.normalisation_config = cfg;
        self.normalize_enabled = cfg.enabled;
        self.apply_effective_volume()
    }

    pub fn set_normalisation_data(&mut self, data: NormalisationData) -> Result<()> {
        self.normalisation_data = data;
        self.track_gain_db = data.track_gain_db as f32;
        self.track_peak = data.track_peak as f32;
        self.apply_effective_volume()
    }

    pub fn normalisation_factor(&self) -> f64 {
        let mut cfg = self.normalisation_config;
        cfg.enabled = self.normalize_enabled;
        compute_normalisation_factor(&cfg, self.normalisation_data)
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
        self.normalisation_config.enabled = normalize_enabled;
        self.normalisation_data.track_gain_db = track_gain_db as f64;
        self.normalisation_data.track_peak = peak as f64;
        self.apply_effective_volume()
    }

    /// Returns the combined linear volume (`user_volume * normalisation_factor()`)
    /// synchronized with [`NormalisationConfig`] (including `pregain_db`, `Album`/`Track`,
    /// and `Basic`/`Dynamic` modes).
    pub fn effective_volume(&self) -> f32 {
        ((self.user_volume as f64) * self.normalisation_factor()).clamp(0.0, 1.0) as f32
    }

    fn apply_effective_volume(&mut self) -> Result<()> {
        if self.pcm_mode {
            // Engine DSP already applies normalisation + soft-knee limiter + smooth volume ramp;
            // keep backend at unity so PCM is never scaled twice.
            self.backend.set_volume(1.0)
        } else {
            let eff = self.effective_volume();
            self.backend.set_volume(eff)
        }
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
    /// - Emits `TimeToPreloadNextTrack` 30 s before track end when no next track is preloaded
    /// - Executes true gapless handoff in PCM mode (without flush/reload) or stream reload in URL mode
    /// - Monitors both `playing` and `loading` states for 7s stalls
    /// - Applies exponential backoff (`1s -> 2s -> 4s`) capped at `MAX_RECOVERY_ATTEMPTS = 3`
    pub fn tick(&mut self, now_ms: u64) -> Vec<AudioEvent> {
        let mut events = Vec::new();
        let pos = self.current_track_position_ms();

        if !self.playing && !self.loading {
            self.last_progress_ms = pos;
            self.last_advance_epoch_ms = now_ms;
            return events;
        }

        // Check gapless handoff / end-of-track when playing (by duration OR hardware EOS)
        let reached_end = self.playing
            && ((self.duration_ms > 0 && pos >= self.duration_ms) || self.backend.is_ended());
        if reached_end {
            if let Some(next_url) = self.next_track_url.take() {
                let next_dur = self.next_track_duration_ms;
                self.next_track_duration_ms = 0;
                let next_norm = self.next_track_normalisation.take();

                if self.pcm_mode {
                    // True gapless transition in PCM mode: no flush, no limiter reset, no reload.
                    let ev = self.transition_gapless_pcm(next_url, next_dur, next_norm, now_ms);
                    events.push(ev);
                    return events;
                }

                // URL-stream mode: backend pulls the new stream URL directly.
                self.flush_buffers();
                let incoming_norm = next_norm.unwrap_or_default();
                self.normalisation_data = incoming_norm;
                self.track_gain_db = incoming_norm.track_gain_db as f32;
                self.track_peak = incoming_norm.track_peak as f32;

                match self.backend.load_stream(&next_url, self.quality) {
                    Ok(()) => match self.backend.play() {
                        Ok(()) => {
                            self.current_url = Some(next_url.clone());
                            self.duration_ms = next_dur;
                            self.track_start_offset_ms = 0;
                            self.suggested_preload_next = false;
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

        // Request preloading of the next track when within 30 s of track end (librespot parity)
        if self.playing
            && !self.suggested_preload_next
            && self.next_track_url.is_none()
            && self.duration_ms > 0
        {
            let remaining_ms = self.duration_ms.saturating_sub(pos);
            if remaining_ms < PRELOAD_NEXT_TRACK_BEFORE_END_MS {
                self.suggested_preload_next = true;
                events.push(AudioEvent::TimeToPreloadNextTrack { remaining_ms });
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
            let _ = self.backend.recover_pipeline();
            self.flush_buffers();
            self.seek_envelope.close();
            self.seek_envelope.fade_in();
            if self.backend.load_stream(&url, self.quality).is_ok()
                && self.backend.seek_ms(pos).is_ok()
                && self.backend.play().is_ok()
            {
                self.track_start_offset_ms = 0;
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

    fn make_stereo_pcm(sample_l: i16, sample_r: i16, frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * 4);
        let lb = sample_l.to_le_bytes();
        let rb = sample_r.to_le_bytes();
        for _ in 0..frames {
            out.extend_from_slice(&lb);
            out.extend_from_slice(&rb);
        }
        out
    }

    #[test]
    fn test_no_double_volume_or_replay_gain_scaling_with_webos_backend() {
        // Strict integration test: AudioEngine<WebOsAudioBackend> with volume = 0.5 (-6 dB)
        // and ReplayGain = -6.0 dB must produce total attenuation of -12 dB (~0.25x),
        // NEVER -24 dB (~0.0625x from double scaling).
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 32_768,
            capacity_bytes: 65_536,
        };
        let mut engine = AudioEngine::with_watermarks(
            WebOsAudioBackend::new("com.spotirust.tv"),
            AudioQuality::High320,
            wm,
        );
        engine
            .load_track("https://audio.example/single-dsp.ogg", 180_000, 1_000)
            .unwrap();
        engine.set_volume(0.5).unwrap();
        engine.set_replay_gain(-6.0, 1.0, true).unwrap();
        engine.play(1_000).unwrap();

        // Feed > 50 ms (2500 frames @ 44.1 kHz) so look-ahead (353 frames), fade-in (661 frames),
        // and volume ramp (1323 frames) all settle completely.
        let frames = 2_500usize;
        let input_amp: i16 = 20_000;
        let pcm = make_stereo_pcm(input_amp, input_amp, frames);
        assert_eq!(engine.push_pcm_ring(&pcm), frames * 4);
        assert!(engine.is_pcm_mode());

        let (fed, evs) = engine.drain_ring_to_backend(frames * 4).unwrap();
        assert_eq!(fed, frames * 4);
        assert!(evs.is_empty());

        let out = engine.backend().last_pcm_bytes();
        assert_eq!(out.len(), frames * 4);
        let settled_l = i16::from_le_bytes([out[out.len() - 4], out[out.len() - 3]]) as f64;
        let settled_r = i16::from_le_bytes([out[out.len() - 2], out[out.len() - 1]]) as f64;

        // Expected: 20_000 * 10^(-6/20) * 0.5 = 20_000 * 0.501187 * 0.5 ≈ 5012 (-12.0 dB)
        // Double-scaled bug would have produced ~1256 (-24.0 dB).
        let expected = (input_amp as f64) * db_to_ratio(-6.0) * 0.5;
        assert!(
            (settled_l - expected).abs() < 25.0,
            "expected ~{:.1} (-12 dB), got {:.1} (ratio {:.4})",
            expected,
            settled_l,
            settled_l / (input_amp as f64)
        );
        assert!(
            (settled_r - expected).abs() < 25.0,
            "right channel mismatch: expected ~{:.1}, got {:.1}",
            expected,
            settled_r
        );
    }

    #[test]
    fn test_backpressure_partial_write_and_error_retry_lose_zero_bytes_and_no_double_dsp() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 16_384,
            capacity_bytes: 32_768,
        };
        let mut engine = AudioEngine::with_watermarks(
            HeadlessAudioBackend::new(),
            AudioQuality::High320,
            wm,
        );
        engine
            .load_track("https://audio.example/backpressure.ogg", 180_000, 1_000)
            .unwrap();
        engine.set_volume(0.5).unwrap();
        engine.play(1_000).unwrap();

        // Push 2000 frames (8000 bytes) of constant PCM
        let frames = 2_000usize;
        let pcm = make_stereo_pcm(16_000, 16_000, frames);
        assert_eq!(engine.push_pcm_ring(&pcm), frames * 4);

        // Simulate transient backend error on first drain attempt
        engine.backend_mut().fail_next_feed = true;
        assert!(engine.drain_ring_to_backend(frames * 4).is_err());
        assert_eq!(engine.pending_pcm_bytes(), frames * 4);
        assert_eq!(engine.backend().fed_bytes, 0);

        // Now simulate backend accepting only 2000 bytes per call (4 partial writes)
        engine.backend_mut().max_feed_chunk_bytes = Some(2_000);
        let mut total_fed = 0usize;
        for _ in 0..4 {
            let (fed, _) = engine.drain_ring_to_backend(frames * 4).unwrap();
            assert_eq!(fed, 2_000);
            total_fed += fed;
        }
        assert_eq!(total_fed, frames * 4);
        assert_eq!(engine.pending_pcm_bytes(), 0);
        assert_eq!(engine.backend().fed_bytes, frames * 4);

        // Verify last sample was scaled ONCE by 0.5 (~8000), NOT twice (~4000) or 5 times!
        let last_chunk = engine.backend().buffered_pcm.last().unwrap();
        let last_l = i16::from_le_bytes([
            last_chunk[last_chunk.len() - 4],
            last_chunk[last_chunk.len() - 3],
        ]);
        assert!(
            (last_l - 8_000).abs() < 30,
            "retried PCM was re-processed by DSP! got {}",
            last_l
        );
    }

    #[test]
    fn test_sample_rate_48000_hz_across_engine_and_backend() {
        let mut engine = AudioEngine::with_sample_rate(
            WebOsAudioBackend::new("com.spotirust.tv"),
            AudioQuality::High320,
            48_000,
        );
        assert_eq!(engine.sample_rate(), 48_000);
        assert_eq!(engine.backend().sample_rate(), 48_000);
        // 8 ms look-ahead @ 48 kHz = 384 frames (vs 353 @ 44.1 kHz)
        assert_eq!(engine.limiter().lookahead_frames(), 384);
        // 200 ms prebuffer @ 48 kHz = 9600 frames * 4 = 38,400 bytes
        assert_eq!(engine.ring_buffer().watermarks().prebuffer_bytes, 38_400);

        engine
            .load_track("https://audio.example/48k.ogg", 60_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();

        // Push 1 second of 48 kHz PCM (192,000 bytes) in 12,000-byte chunks
        let chunk = make_stereo_pcm(4_000, 4_000, 3_000); // 12,000 bytes = 62.5 ms @ 48 kHz
        for _ in 0..16 {
            assert_eq!(engine.push_pcm_ring(&chunk), chunk.len());
            let _ = engine.drain_ring_to_backend(chunk.len()).unwrap();
        }
        // Drain remaining prebuffered frames
        while engine.queued_pcm_bytes() > 0 {
            let (fed, _) = engine.drain_ring_to_backend(32_768).unwrap();
            if fed == 0 {
                break;
            }
        }
        assert_eq!(engine.backend().position_ms(), 1_000);

        // Dynamic sample rate switch to 44.1 kHz updates limiter & backend
        engine.set_sample_rate(44_100);
        assert_eq!(engine.sample_rate(), 44_100);
        assert_eq!(engine.backend().sample_rate(), 44_100);
        assert_eq!(engine.limiter().lookahead_frames(), 353);
    }

    #[test]
    fn test_true_gapless_pcm_transition_without_flush_or_reload() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 4_096,
            capacity_bytes: 8_192,
        };
        let mut engine = AudioEngine::with_watermarks(
            HeadlessAudioBackend::new(),
            AudioQuality::High320,
            wm,
        );
        engine
            .load_track("https://audio.example/track1.ogg", 60_000, 1_000)
            .unwrap();
        engine.set_replay_gain(-6.0, 1.0, true).unwrap();
        engine.play(1_000).unwrap();

        let loads_before = engine.backend().load_count;
        let flushes_before = engine.backend().flush_count;

        // Preload track 2 with -3 dB ReplayGain
        engine.preload_next_with_normalisation(
            Some("https://audio.example/track2.ogg".into()),
            45_000,
            Some(NormalisationData {
                track_gain_db: -3.0,
                track_peak: 0.95,
                album_gain_db: -3.0,
                album_peak: 0.95,
            }),
        );

        // Push track 1 PCM, mark EOS, drain track 1 completely
        assert_eq!(engine.push_pcm_ring(&make_stereo_pcm(10_000, 10_000, 8)), 32);
        engine.mark_stream_eos();
        let (fed1, evs1) = engine.drain_ring_to_backend(32).unwrap();
        assert_eq!(fed1, 32);
        assert!(evs1.is_empty());

        // Next drain hits EOS -> seamless gapless transition WITHOUT flush or load_stream!
        let (fed_eos, evs_eos) = engine.drain_ring_to_backend(32).unwrap();
        assert_eq!(fed_eos, 0);
        assert_eq!(
            evs_eos,
            vec![AudioEvent::GaplessTransition {
                url: "https://audio.example/track2.ogg".into()
            }]
        );
        assert_eq!(engine.backend().load_count, loads_before);
        assert_eq!(engine.backend().flush_count, flushes_before);
        assert_eq!(engine.current_url(), Some("https://audio.example/track2.ogg"));
        assert!(!engine.ring_buffer().is_eos());
        assert!((engine.normalisation_factor() - db_to_ratio(-3.0)).abs() < 1e-6);

        // Track 2 PCM immediately flows through the same continuous pipeline
        assert_eq!(engine.push_pcm_ring(&make_stereo_pcm(10_000, 10_000, 8)), 32);
        let (fed2, evs2) = engine.drain_ring_to_backend(32).unwrap();
        assert_eq!(fed2, 32);
        assert!(evs2.is_empty());
    }

    #[test]
    fn test_pause_and_focus_lost_feed_real_fade_out_tail_in_pcm_mode() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 16_384,
            capacity_bytes: 32_768,
        };
        let mut engine = AudioEngine::with_watermarks(
            HeadlessAudioBackend::new(),
            AudioQuality::High320,
            wm,
        );
        engine
            .load_track("https://audio.example/fade.ogg", 180_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();

        // Prime limiter + open fade-in envelope with initial audio
        let prime = make_stereo_pcm(12_000, 12_000, 1_500);
        assert_eq!(engine.push_pcm_ring(&prime), prime.len());
        let _ = engine.drain_ring_to_backend(prime.len()).unwrap();
        assert!(engine.seek_envelope().is_open());

        // Queue buffered PCM, then pause -> must drain a fade-out tail down to 0
        assert_eq!(
            engine.push_pcm_ring(&make_stereo_pcm(12_000, 12_000, 1_000)),
            4_000
        );
        let chunks_before = engine.backend().buffered_chunks();
        engine.pause(2_000).unwrap();
        assert!(
            engine.backend().buffered_chunks() > chunks_before,
            "pause() in PCM mode must feed a fade-out tail"
        );
        let tail = engine.backend().buffered_pcm.last().unwrap();
        let first_l = i16::from_le_bytes([tail[0], tail[1]]);
        let last_l = i16::from_le_bytes([tail[tail.len() - 4], tail[tail.len() - 3]]);
        assert!(first_l > 8_000, "fade-out should start near full level, got {}", first_l);
        assert!(last_l.abs() < 200, "fade-out must reach ~0 at tail end, got {}", last_l);
        assert!(engine.seek_envelope().is_silent());

        // Resume + focus lost also feeds a fade-out tail and closes envelope
        engine.play(3_000).unwrap();
        let prime2 = make_stereo_pcm(12_000, 12_000, 1_500);
        assert_eq!(engine.push_pcm_ring(&prime2), prime2.len());
        let _ = engine.drain_ring_to_backend(prime2.len()).unwrap();
        assert_eq!(
            engine.push_pcm_ring(&make_stereo_pcm(12_000, 12_000, 1_000)),
            4_000
        );
        let chunks_before_focus = engine.backend().buffered_chunks();
        engine.on_focus_lost(4_000).unwrap();
        assert!(engine.backend().buffered_chunks() > chunks_before_focus);
        assert!(engine.seek_envelope().is_silent());
    }

    #[test]
    fn test_effective_volume_syncs_with_normalisation_config() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine.set_volume(0.8).unwrap();
        engine
            .set_normalisation_data(NormalisationData {
                track_gain_db: -6.0,
                track_peak: 0.9,
                album_gain_db: -2.0,
                album_peak: 0.95,
            })
            .unwrap();
        engine
            .set_normalisation_config(NormalisationConfig {
                enabled: true,
                norm_type: NormalisationType::Album,
                method: NormalisationMethod::Basic,
                pregain_db: -2.0,
                auto_as_album: false,
            })
            .unwrap();
        // Album gain (-2 dB) + pregain (-2 dB) = -4 dB; effective = 0.8 * 10^(-4/20)
        let expected = (0.8 * db_to_ratio(-4.0)) as f32;
        assert!(
            (engine.effective_volume() - expected).abs() < 1e-5,
            "effective_volume {} vs expected {}",
            engine.effective_volume(),
            expected
        );
    }

    #[test]
    fn test_ring_buffer_wraparound_watermarks_and_backpressure() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 24,
            capacity_bytes: 32,
        };
        let mut rb = PcmRingBuffer::new(wm);
        assert_eq!(rb.state(), BufferState::Prebuffering);
        assert!(rb.needs_refill());

        // Below prebuffer -> pull_for_playback stays in Buffering
        assert_eq!(rb.push(&[1u8; 12]), 12);
        let mut out = [0u8; 8];
        assert_eq!(rb.pull_for_playback(&mut out), PlaybackPull::Buffering);

        // Push past prebuffer and high-water; capacity clamps excess bytes (backpressure)
        assert_eq!(rb.push(&[2u8; 28]), 20); // only 20 bytes free out of 32
        assert_eq!(rb.len(), 32);
        assert_eq!(rb.free_space(), 0);
        assert!(rb.is_high_water());

        // Pull transitions to Playing/HighWater and reads FIFO bytes accurately across wrap
        assert_eq!(
            rb.pull_for_playback(&mut out),
            PlaybackPull::Data {
                bytes: 8,
                rebuffer_completed: false
            }
        );
        assert_eq!(out, [1u8; 8]);

        // Write more to force wrap-around across end of backing Vec
        assert_eq!(rb.push(&[3u8; 8]), 8);
        assert_eq!(rb.len(), 32);

        let mut all = [0u8; 32];
        assert_eq!(
            rb.pull_for_playback(&mut all),
            PlaybackPull::Data {
                bytes: 32,
                rebuffer_completed: false
            }
        );
        assert_eq!(&all[..4], &[1u8; 4]);
        assert_eq!(&all[4..24], &[2u8; 20]);
        assert_eq!(&all[24..32], &[3u8; 8]);
        assert!(rb.is_empty());
    }

    #[test]
    fn test_ring_buffer_underrun_rebuffer_recovery_and_eos_drain() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 48,
            capacity_bytes: 64,
        };
        let mut engine = AudioEngine::with_watermarks(
            HeadlessAudioBackend::new(),
            AudioQuality::High320,
            wm,
        );
        engine
            .load_track("https://audio.example/ring.ogg", 180_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();

        // Fill to prebuffer (16 bytes) and drain completely
        assert_eq!(engine.push_pcm_ring(&make_stereo_pcm(1000, 1000, 4)), 16);
        let (fed, evs) = engine.drain_ring_to_backend(16).unwrap();
        assert_eq!(fed, 16);
        assert!(evs.is_empty());

        // Next drain with empty ring buffer triggers Underrun + UnderrunRebuffering
        let (fed_dry, evs_dry) = engine.drain_ring_to_backend(16).unwrap();
        assert_eq!(fed_dry, 0);
        assert_eq!(engine.buffer_state(), BufferState::UnderrunRebuffering);
        assert_eq!(engine.underrun_count(), 1);
        assert_eq!(
            evs_dry,
            vec![AudioEvent::Underrun {
                position_ms: 0,
                underrun_count: 1
            }]
        );

        // Partial refill (8 bytes < 16 prebuffer) stays buffering without draining
        assert_eq!(engine.push_pcm_ring(&make_stereo_pcm(1000, 1000, 2)), 8);
        let (fed_wait, evs_wait) = engine.drain_ring_to_backend(8).unwrap();
        assert_eq!(fed_wait, 0);
        assert!(evs_wait.is_empty());

        // Refill to 16 bytes -> RebufferComplete and resumes feeding
        assert_eq!(engine.push_pcm_ring(&make_stereo_pcm(1000, 1000, 2)), 8);
        let (fed_rec, evs_rec) = engine.drain_ring_to_backend(16).unwrap();
        assert_eq!(fed_rec, 16);
        assert_eq!(
            evs_rec,
            vec![AudioEvent::RebufferComplete { buffered_bytes: 16 }]
        );

        // EOS tail < prebuffer drains cleanly without triggering a false underrun
        assert_eq!(engine.push_pcm_ring(&make_stereo_pcm(500, 500, 1)), 4);
        engine.mark_stream_eos();
        let (fed_tail, evs_tail) = engine.drain_ring_to_backend(16).unwrap();
        assert_eq!(fed_tail, 4);
        assert!(evs_tail.is_empty());
        let (fed_eos, evs_eos) = engine.drain_ring_to_backend(16).unwrap();
        assert_eq!(fed_eos, 0);
        assert!(evs_eos.is_empty());
        assert_eq!(engine.underrun_count(), 1);
    }

    #[test]
    fn test_smooth_volume_ramping_and_retargeting() {
        let mut ramp = VolumeRamp::new(48_000, 30, 0.0);
        let expected_frames = 48_000 * 30 / 1_000; // 1440 frames
        ramp.set_target(1.0);
        assert!(ramp.is_ramping());

        let mut prev = -1.0f32;
        for f in 0..expected_frames {
            let g = ramp.next_gain();
            let expected = f as f32 / expected_frames as f32;
            assert!((g - expected).abs() < 1e-4, "frame {}: {} vs {}", f, g, expected);
            assert!(g >= prev, "ramp must be monotonic");
            prev = g;
        }
        assert_eq!(ramp.next_gain(), 1.0);
        assert!(!ramp.is_ramping());

        // Retarget mid-ramp from 0.0 -> 1.0, then at 1/3 point retarget to 0.0: no jump
        let mut ramp2 = VolumeRamp::new(48_000, 30, 0.0);
        ramp2.set_target(1.0);
        for _ in 0..480 {
            ramp2.next_gain();
        }
        let mid = ramp2.current();
        assert!(mid > 0.3 && mid < 0.4);
        ramp2.set_target(0.0);
        assert_eq!(ramp2.next_gain(), mid);
        for _ in 1..1440 {
            ramp2.next_gain();
        }
        assert_eq!(ramp2.next_gain(), 0.0);
    }

    #[test]
    fn test_soft_knee_lookahead_limiter_spotifast_invariants() {
        let rate = 44_100.0;
        let delay = 353usize;

        // 1. Quiet signal below knee (-2 dBFS) passes through untouched after look-ahead delay
        let mut lim = SoftKneeLimiter::new(rate);
        assert_eq!(lim.lookahead_frames(), delay);
        let mut quiet = vec![0.5f64; delay * 4];
        lim.process_f64(&mut quiet, 1.0);
        for &s in &quiet[delay * 2..] {
            assert!((s - 0.5).abs() < 1e-12);
        }

        // 2. +12 dB boost (4.0x) is held strictly <= 1.0 and settles near -1 dBFS (~0.891)
        let mut lim2 = SoftKneeLimiter::new(rate);
        let mut loud = vec![4.0f64; 44_100 * 2];
        lim2.process_f64(&mut loud, 1.0);
        let max_peak = loud.iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        assert!(max_peak <= 1.0, "peak exceeded full scale: {}", max_peak);
        let settled = loud[80_000..].iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        let target = db_to_ratio(LIMITER_THRESHOLD_DB);
        assert!(
            (settled - target).abs() < 0.01,
            "settled {} vs target {}",
            settled,
            target
        );

        // 3. Sudden transient is caught by 8 ms look-ahead before arriving at output
        let mut lim3 = SoftKneeLimiter::new(rate);
        let mut trans = vec![0.0f64; delay * 2];
        trans.extend(vec![4.0f64; delay * 4]);
        lim3.process_f64(&mut trans, 1.0);
        let peak_t = trans.iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        assert!(peak_t < 0.95, "look-ahead missed transient: {}", peak_t);
        assert!(peak_t > target);

        // 4. Stereo-linked gain preserves L/R proportion
        let mut lim4 = SoftKneeLimiter::new(rate);
        let mut stereo = Vec::with_capacity(delay * 8);
        for _ in 0..(delay * 4) {
            stereo.push(4.0);
            stereo.push(0.25);
        }
        lim4.process_f64(&mut stereo, 1.0);
        for frame in stereo[delay * 2..].chunks(2) {
            let ratio = frame[0] / frame[1];
            assert!((ratio - 16.0).abs() < 1e-9, "stereo image shifted: {}", ratio);
        }
    }

    #[test]
    fn test_seek_flush_applies_click_free_fade_in_and_clears_limiter_history() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 8192,
            capacity_bytes: 16384,
        };
        let mut engine = AudioEngine::with_watermarks(
            HeadlessAudioBackend::new(),
            AudioQuality::High320,
            wm,
        );
        engine
            .load_track("https://audio.example/seek.ogg", 180_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();

        // Seek resets ring buffer + limiter + arms fade-in envelope starting at 0.0
        engine.push_pcm_ring(&make_stereo_pcm(20_000, 20_000, 200));
        engine.seek_ms(30_000, 2_000).unwrap();
        assert_eq!(engine.queued_pcm_bytes(), 0);
        assert_eq!(engine.seek_envelope().level(), 0.0);
        assert!(engine.seek_flush_count() >= 1);

        // Push post-seek constant PCM and drain through DSP chain
        let frames = 1000usize;
        engine.push_pcm_ring(&make_stereo_pcm(10_000, 10_000, frames));
        let (fed, _) = engine.drain_ring_to_backend(frames * 4).unwrap();
        assert_eq!(fed, frames * 4);

        let fed_buf = &engine.backend().buffered_pcm[0];
        let first_l = i16::from_le_bytes([fed_buf[0], fed_buf[1]]);
        assert_eq!(first_l, 0, "first post-seek sample must start at 0 to avoid click");
        let last_l = i16::from_le_bytes([fed_buf[fed_buf.len() - 4], fed_buf[fed_buf.len() - 3]]);
        assert!(
            last_l > 9_000,
            "post-seek fade-in must reach full level after 15 ms, got {}",
            last_l
        );
    }

    #[test]
    fn test_stall_three_attempt_backoff_and_recovery_failed() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::Normal160);
        engine
            .load_track("https://audio.example/stall.ogg", 240_000, 10_000)
            .unwrap();
        engine.play(10_000).unwrap();

        // Attempt 1 at t = 17_000 (7s quiet); next backoff = 1s (until 18_000)
        let ev1 = engine.tick(17_000);
        assert_eq!(
            ev1,
            vec![
                AudioEvent::Stalled {
                    position_ms: 0,
                    attempt: 1
                },
                AudioEvent::RecoveryStarted {
                    position_ms: 0,
                    attempt: 1
                },
            ]
        );
        assert!(engine.tick(17_500).is_empty());

        // Attempt 2 at t = 18_000; next backoff = 2s (until 20_000)
        let ev2 = engine.tick(18_000);
        assert_eq!(
            ev2,
            vec![
                AudioEvent::Stalled {
                    position_ms: 0,
                    attempt: 2
                },
                AudioEvent::RecoveryStarted {
                    position_ms: 0,
                    attempt: 2
                },
            ]
        );
        assert!(engine.tick(19_000).is_empty());

        // Attempt 3 at t = 20_000; next backoff = 4s (until 24_000)
        let ev3 = engine.tick(20_000);
        assert_eq!(
            ev3,
            vec![
                AudioEvent::Stalled {
                    position_ms: 0,
                    attempt: 3
                },
                AudioEvent::RecoveryStarted {
                    position_ms: 0,
                    attempt: 3
                },
            ]
        );
        assert!(engine.tick(23_000).is_empty());

        // After 3 failed attempts + 4s backoff -> RecoveryFailed
        let ev4 = engine.tick(24_000);
        assert_eq!(
            ev4,
            vec![AudioEvent::RecoveryFailed {
                position_ms: 0,
                attempts: 3
            }]
        );
        assert!(!engine.is_playing());
        assert_eq!(engine.backend().recover_count, 3);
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
                AudioEvent::Stalled {
                    position_ms: 0,
                    attempt: 1
                },
                AudioEvent::RecoveryStarted {
                    position_ms: 0,
                    attempt: 1
                },
            ]
        );
    }

    #[test]
    fn test_gapless_preload_signal_and_normalisation_handoff() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine
            .load_track("https://audio.example/track1.ogg", 60_000, 1_000)
            .unwrap();
        engine.set_replay_gain(-6.0, 0.9, true).unwrap();
        engine.play(1_000).unwrap();

        // Advance to 35s (25s remaining < 30s lead time) -> emits TimeToPreloadNextTrack once
        engine.backend_mut().advance_ms(35_000);
        let evs_preload = engine.tick(36_000);
        assert_eq!(
            evs_preload,
            vec![AudioEvent::TimeToPreloadNextTrack {
                remaining_ms: 25_000
            }]
        );
        // Should not emit duplicate preload events on subsequent ticks
        engine.backend_mut().advance_ms(5_000);
        assert!(engine.tick(41_000).is_empty());

        // Preload next track with its own ReplayGain (-3 dB)
        engine.preload_next_with_normalisation(
            Some("https://audio.example/track2.ogg".into()),
            45_000,
            Some(NormalisationData {
                track_gain_db: -3.0,
                track_peak: 0.95,
                album_gain_db: -2.0,
                album_peak: 0.98,
            }),
        );

        // Reach end of track 1 -> seamless gapless transition carries track 2's ReplayGain
        engine.backend_mut().advance_ms(20_000);
        let evs_tr = engine.tick(61_000);
        assert_eq!(
            evs_tr,
            vec![AudioEvent::GaplessTransition {
                url: "https://audio.example/track2.ogg".into()
            }]
        );
        let expected_v = compute_replay_gain(-3.0, 0.95, true);
        assert!((engine.effective_volume() - expected_v).abs() < 1e-5);
    }

    #[test]
    fn test_gapless_resets_replay_gain_and_handles_load_error() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine
            .load_track("https://audio.example/track1.ogg", 10_000, 1_000)
            .unwrap();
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
    fn test_hardware_eos_triggers_gapless_or_track_ended() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine
            .load_track("https://audio.example/eos.ogg", 180_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();
        engine.backend_mut().set_ended(true);

        let evs = engine.tick(2_000);
        assert_eq!(evs, vec![AudioEvent::TrackEnded]);
        assert!(!engine.is_playing());
    }

    #[test]
    fn test_replay_gain_anti_clipping_and_librespot_normalisation_modes() {
        assert!((compute_replay_gain(6.0, 0.9, false) - 1.0).abs() < 1e-6);
        let g_clip = compute_replay_gain(6.0, 0.8, true);
        assert!((g_clip - 1.25).abs() < 1e-5);
        assert!(g_clip * 0.8 <= 1.0 + 1e-6);
        // NaN / infinite gain falls back safely to unity
        assert_eq!(compute_replay_gain(f32::NAN, 0.8, true), 1.0);

        let data = NormalisationData {
            track_gain_db: 6.0,
            track_peak: 0.9,
            album_gain_db: -4.0,
            album_peak: 0.95,
        };
        // Basic mode clamps at min(gain+pregain, 1.0/peak, 1.0) -> 1.0 (0 dBFS)
        let basic_cfg = NormalisationConfig {
            enabled: true,
            norm_type: NormalisationType::Track,
            method: NormalisationMethod::Basic,
            pregain_db: 3.0,
            auto_as_album: false,
        };
        assert!((compute_normalisation_factor(&basic_cfg, data) - 1.0).abs() < 1e-9);

        // Album mode with pregain (-4 dB + 2 dB = -2 dB)
        let album_cfg = NormalisationConfig {
            enabled: true,
            norm_type: NormalisationType::Album,
            method: NormalisationMethod::Basic,
            pregain_db: 2.0,
            auto_as_album: false,
        };
        let expected_album = db_to_ratio(-2.0);
        assert!((compute_normalisation_factor(&album_cfg, data) - expected_album).abs() < 1e-9);

        // Dynamic mode permits positive boost (+6 dB + 3 dB = +9 dB) for SoftKneeLimiter to tame
        let dyn_cfg = NormalisationConfig {
            enabled: true,
            norm_type: NormalisationType::Track,
            method: NormalisationMethod::Dynamic,
            pregain_db: 3.0,
            auto_as_album: false,
        };
        let expected_dyn = db_to_ratio(9.0);
        assert!((compute_normalisation_factor(&dyn_cfg, data) - expected_dyn).abs() < 1e-9);

        // Runaway +60 dB tag is clamped safely to 8.0 (+18 dB)
        let extreme = NormalisationData {
            track_gain_db: 60.0,
            ..data
        };
        assert_eq!(compute_normalisation_factor(&dyn_cfg, extreme), 8.0);
    }

    #[test]
    fn test_interpolated_60fps_clock() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine
            .load_track("https://audio.example/lyrics.ogg", 5_000, 100)
            .unwrap();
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

        // Feeding raw PCM directly with 0.5 volume scales s16le samples and advances hw_position_ms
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

    #[test]
    fn test_gapless_pcm_transition_with_webos_backend_and_tick_tracks_relative_position() {
        let wm = BufferWatermarks {
            prebuffer_bytes: 16,
            low_water_bytes: 8,
            high_water_bytes: 16_384,
            capacity_bytes: 32_768,
        };
        let mut engine = AudioEngine::with_watermarks(
            WebOsAudioBackend::new("com.spotirust.tv"),
            AudioQuality::High320,
            wm,
        );
        // Track 1: 60s @ 44.1 kHz
        engine
            .load_track("pcm://track1", 60_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();
        engine.preload_next(Some("pcm://track2".into()), 45_000);

        // Feed exactly 60 seconds of stereo s16le PCM (60 * 176,400 = 10,584,000 bytes) in 1s chunks
        let one_sec_chunk = make_stereo_pcm(2_000, 2_000, 44_100);
        assert_eq!(one_sec_chunk.len(), 176_400);
        // Push in 17,640-byte (100 ms) subchunks so ring buffer never overflows
        for sec in 0..60 {
            for sub in 0..10 {
                let start = sub * 17_640;
                let slice = &one_sec_chunk[start..start + 17_640];
                assert_eq!(engine.push_pcm_ring(slice), 17_640);
                let (fed, _) = engine.drain_ring_to_backend(17_640).unwrap();
                assert_eq!(fed, 17_640);
            }
            if sec < 59 {
                let evs = engine.tick(1_000 + ((sec as u64 + 1) * 1_000));
                assert!(
                    !evs.contains(&AudioEvent::TrackEnded),
                    "unexpected TrackEnded during track 1 at sec {}",
                    sec
                );
            }
        }
        assert_eq!(engine.backend().position_ms(), 60_000);

        // Mark EOS of track 1 and trigger gapless PCM transition to track 2 (45s)
        engine.mark_stream_eos();
        let (fed_eos, evs_eos) = engine.drain_ring_to_backend(16).unwrap();
        assert_eq!(fed_eos, 0);
        assert_eq!(
            evs_eos,
            vec![AudioEvent::GaplessTransition {
                url: "pcm://track2".into()
            }]
        );

        // Immediately after transition: tick() MUST NOT end track 2 prematurely!
        assert_eq!(engine.current_track_position_ms(), 0);
        let evs_start = engine.tick(61_000);
        assert!(
            evs_start.is_empty(),
            "track 2 ended immediately after gapless transition: {:?}",
            evs_start
        );
        assert!(engine.is_playing());

        // Feed 10 seconds of track 2 PCM -> relative position must be 10,000 ms (backend is at 70,000 ms)
        for _ in 0..10 {
            for sub in 0..10 {
                let start = sub * 17_640;
                let slice = &one_sec_chunk[start..start + 17_640];
                assert_eq!(engine.push_pcm_ring(slice), 17_640);
                let (fed, _) = engine.drain_ring_to_backend(17_640).unwrap();
                assert_eq!(fed, 17_640);
            }
        }
        assert_eq!(engine.backend().position_ms(), 70_000);
        assert_eq!(engine.current_track_position_ms(), 10_000);
        let evs_mid = engine.tick(71_000);
        assert!(evs_mid.is_empty());
        assert_eq!(engine.interpolated_position_ms(71_000), 10_000);

        // Feed remaining 35 seconds of track 2 PCM -> relative position reaches 45,000 ms -> TrackEnded!
        for _ in 0..35 {
            for sub in 0..10 {
                let start = sub * 17_640;
                let slice = &one_sec_chunk[start..start + 17_640];
                assert_eq!(engine.push_pcm_ring(slice), 17_640);
                let (fed, _) = engine.drain_ring_to_backend(17_640).unwrap();
                assert_eq!(fed, 17_640);
            }
        }
        assert_eq!(engine.backend().position_ms(), 105_000);
        assert_eq!(engine.current_track_position_ms(), 45_000);
        let evs_end = engine.tick(106_000);
        assert_eq!(evs_end, vec![AudioEvent::TrackEnded]);
        assert!(!engine.is_playing());
    }

    #[test]
    fn test_focus_lost_stops_playing_and_prevents_false_stall_in_background() {
        let mut engine = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
        engine
            .load_track("https://audio.example/focus.ogg", 180_000, 1_000)
            .unwrap();
        engine.play(1_000).unwrap();
        assert!(engine.is_playing());

        // Lose focus at t = 2_000 (1s into playback)
        engine.on_focus_lost(2_000).unwrap();
        assert!(!engine.is_playing(), "playing must be false while unfocused");
        assert_eq!(engine.interpolated_position_ms(17_000), 1_000);

        // 15 seconds later in background -> MUST NOT fire false AudioEvent::Stalled!
        let bg_events = engine.tick(17_000);
        assert!(
            bg_events.is_empty(),
            "background focus-lost must not trigger stall recovery: {:?}",
            bg_events
        );
        assert!(!engine.is_stalled());

        // Regain focus -> resumes playing cleanly
        engine.on_focus_gained(18_000).unwrap();
        assert!(engine.is_playing());
    }
}
