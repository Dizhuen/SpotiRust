//! Std-only audio decoding, format detection, TPDF dithering (`librespot`),
//! phase-preserving 64-tap Blackman-windowed polyphase sinc stereo resampling (`spotifast`),
//! and drift-slew / snap playback clock synchronization (`rustc 1.63.0`-compatible).

use spotirust_core::error::{Error, Result};
use std::f64::consts::PI;
use std::time::{SystemTime, UNIX_EPOCH};

// ============================================================================
// Audio Container / Stream Format Detection (Magic Bytes)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioContainerFormat {
    Wav,
    OggVorbis,
    Flac,
    Mp3,
    AacAdts,
    Mp4M4a,
    Unknown,
}

/// Detects the audio container/codec format from leading magic bytes without panicking.
pub fn detect_audio_format(bytes: &[u8]) -> AudioContainerFormat {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return AudioContainerFormat::Wav;
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"OggS" {
        return AudioContainerFormat::OggVorbis;
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"fLaC" {
        return AudioContainerFormat::Flac;
    }
    if bytes.len() >= 8 && &bytes[4..8] == b"ftyp" {
        return AudioContainerFormat::Mp4M4a;
    }
    if bytes.len() >= 3 && &bytes[0..3] == b"ID3" {
        return AudioContainerFormat::Mp3;
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF {
        let b1 = bytes[1];
        // ADTS syncword: 12 bits 0xFFF, layer bits (bits 1..2) == 00 -> (b1 & 0xF6) == 0xF0
        if (b1 & 0xF6) == 0xF0 {
            return AudioContainerFormat::AacAdts;
        }
        // Raw MPEG audio frame sync: 11 bits 0xFFE, valid version != 01, valid layer != 00
        let version_bits = (b1 >> 3) & 0x03;
        let layer_bits = (b1 >> 1) & 0x03;
        if (b1 & 0xE0) == 0xE0 && version_bits != 0x01 && layer_bits != 0x00 {
            return AudioContainerFormat::Mp3;
        }
    }
    AudioContainerFormat::Unknown
}

// ============================================================================
// Std-Only WAV / PCM Container Decoder (RIFF / fmt / data)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavSampleFormat {
    PcmInt,
    IeeeFloat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavHeader {
    pub sample_format: WavSampleFormat,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub data_offset: usize,
    pub data_len: usize,
}

impl WavHeader {
    /// Number of complete sample frames in the `data` chunk.
    pub fn total_frames(&self) -> usize {
        let bytes_per_sample = (self.bits_per_sample as usize) / 8;
        let frame_bytes = bytes_per_sample.saturating_mul(self.channels as usize);
        if frame_bytes == 0 {
            0
        } else {
            self.data_len / frame_bytes
        }
    }

    /// Approximate track duration in milliseconds.
    pub fn duration_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        ((self.total_frames() as u64).saturating_mul(1_000) / (self.sample_rate as u64)) as u32
    }
}

pub struct WavDecoder;

impl WavDecoder {
    /// Parses a RIFF/WAVE container, safely skipping metadata chunks (`LIST`, `JUNK`, `fact`, etc.)
    /// and validating all offsets and format parameters without panicking.
    pub fn parse(bytes: &[u8]) -> Result<WavHeader> {
        if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err(Error::InvalidInput("Not a valid RIFF/WAVE header".into()));
        }

        let mut offset = 12usize;
        let mut fmt_parsed: Option<(WavSampleFormat, u16, u32, u16)> = None;
        let mut data_span: Option<(usize, usize)> = None;

        while offset.checked_add(8).map_or(false, |end| end <= bytes.len()) {
            let chunk_id = &bytes[offset..offset + 4];
            let chunk_size = u32::from_le_bytes([
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
            ]) as usize;
            let payload_start = offset + 8;
            let payload_end = match payload_start.checked_add(chunk_size) {
                Some(end) if end <= bytes.len() => end,
                _ => {
                    return Err(Error::InvalidInput(
                        "Truncated WAV chunk exceeds buffer bounds".into(),
                    ));
                }
            };

            if chunk_id == b"fmt " {
                if chunk_size < 16 {
                    return Err(Error::InvalidInput("WAV fmt chunk shorter than 16 bytes".into()));
                }
                let p = &bytes[payload_start..payload_end];
                let audio_format = u16::from_le_bytes([p[0], p[1]]);
                let channels = u16::from_le_bytes([p[2], p[3]]);
                let sample_rate = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
                let bits_per_sample = u16::from_le_bytes([p[14], p[15]]);

                let effective_format = if audio_format == 0xFFFE {
                    // WAVE_FORMAT_EXTENSIBLE: SubFormat GUID starts at byte 24 of fmt payload.
                    if chunk_size < 40 {
                        return Err(Error::InvalidInput(
                            "WAV extensible fmt chunk shorter than 40 bytes".into(),
                        ));
                    }
                    u16::from_le_bytes([p[24], p[25]])
                } else {
                    audio_format
                };

                let sample_format = match effective_format {
                    1 => WavSampleFormat::PcmInt,
                    3 => WavSampleFormat::IeeeFloat,
                    other => {
                        return Err(Error::InvalidInput(format!(
                            "Unsupported WAV format tag: 0x{:04x}",
                            other
                        )));
                    }
                };

                if channels == 0 {
                    return Err(Error::InvalidInput("WAV channel count cannot be 0".into()));
                }
                if sample_rate == 0 {
                    return Err(Error::InvalidInput("WAV sample rate cannot be 0".into()));
                }
                match (sample_format, bits_per_sample) {
                    (WavSampleFormat::PcmInt, 8 | 16 | 24 | 32)
                    | (WavSampleFormat::IeeeFloat, 32 | 64) => {}
                    _ => {
                        return Err(Error::InvalidInput(format!(
                            "Unsupported WAV bit depth {} for {:?}",
                            bits_per_sample, sample_format
                        )));
                    }
                }
                fmt_parsed = Some((sample_format, channels, sample_rate, bits_per_sample));
            } else if chunk_id == b"data" {
                data_span = Some((payload_start, chunk_size));
            }

            // RIFF chunks are word-aligned (padded by 1 byte when chunk_size is odd).
            let padded_size = chunk_size.saturating_add(chunk_size & 1);
            offset = match payload_start.checked_add(padded_size) {
                Some(next) => next,
                None => break,
            };
            if fmt_parsed.is_some() && data_span.is_some() {
                break;
            }
        }

        let (sample_format, channels, sample_rate, bits_per_sample) = match fmt_parsed {
            Some(f) => f,
            None => return Err(Error::InvalidInput("WAV missing fmt chunk".into())),
        };
        let (data_offset, data_len) = match data_span {
            Some(d) => d,
            None => return Err(Error::InvalidInput("WAV missing data chunk".into())),
        };

        Ok(WavHeader {
            sample_format,
            channels,
            sample_rate,
            bits_per_sample,
            data_offset,
            data_len,
        })
    }

    /// Decodes a WAV buffer into interleaved stereo `f64` samples in `[-1.0, 1.0]`.
    /// Mono sources are cleanly upmixed to stereo (`[s, s]`).
    pub fn decode_to_stereo_f64(bytes: &[u8]) -> Result<(WavHeader, Vec<f64>)> {
        let header = Self::parse(bytes)?;
        let data = match bytes.get(header.data_offset..header.data_offset + header.data_len) {
            Some(d) => d,
            None => return Err(Error::InvalidInput("WAV data range out of bounds".into())),
        };

        let bytes_per_sample = (header.bits_per_sample as usize) / 8;
        let channels = header.channels as usize;
        let frame_bytes = bytes_per_sample.saturating_mul(channels);
        if frame_bytes == 0 {
            return Err(Error::InvalidInput("Invalid WAV frame size".into()));
        }
        let frames = data.len() / frame_bytes;
        let mut out = Vec::with_capacity(frames.saturating_mul(2));

        for frame_idx in 0..frames {
            let base = frame_idx * frame_bytes;
            let l = decode_wav_sample(
                &data[base..base + bytes_per_sample],
                header.sample_format,
                header.bits_per_sample,
            );
            let r = if channels == 1 {
                l
            } else {
                let r_start = base + bytes_per_sample;
                decode_wav_sample(
                    &data[r_start..r_start + bytes_per_sample],
                    header.sample_format,
                    header.bits_per_sample,
                )
            };
            out.push(l);
            out.push(r);
        }

        Ok((header, out))
    }

    /// Decodes a WAV buffer directly to stereo s16le PCM bytes using `converter` (with TPDF dither).
    pub fn decode_to_stereo_s16le(
        bytes: &[u8],
        converter: &mut PcmConverter,
    ) -> Result<(WavHeader, Vec<u8>)> {
        let (header, stereo_f64) = Self::decode_to_stereo_f64(bytes)?;
        let pcm = converter.f64_to_s16le(&stereo_f64);
        Ok((header, pcm))
    }
}

#[inline]
fn decode_wav_sample(raw: &[u8], fmt: WavSampleFormat, bits: u16) -> f64 {
    match (fmt, bits) {
        (WavSampleFormat::PcmInt, 8) => {
            // 8-bit WAV PCM is unsigned [0..=255] centered at 128.
            ((raw[0] as f64) - 128.0) / 128.0
        }
        (WavSampleFormat::PcmInt, 16) => {
            let s = i16::from_le_bytes([raw[0], raw[1]]);
            (s as f64) / 32_768.0
        }
        (WavSampleFormat::PcmInt, 24) => {
            // Sign-extend 24-bit signed little-endian integer into i32.
            let sign_ext = if (raw[2] & 0x80) != 0 { 0xFF } else { 0x00 };
            let s = i32::from_le_bytes([raw[0], raw[1], raw[2], sign_ext]);
            (s as f64) / 8_388_608.0
        }
        (WavSampleFormat::PcmInt, 32) => {
            let s = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            (s as f64) / 2_147_483_648.0
        }
        (WavSampleFormat::IeeeFloat, 32) => {
            let v = f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f64;
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }
        (WavSampleFormat::IeeeFloat, 64) => {
            let v = f64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

// ============================================================================
// Zero-Dependency PRNG + TPDF / High-Pass TPDF Dithering & PCM Conversion
// (aligned with `librespot/playback/src/dither.rs` & `convert.rs`)
// ============================================================================

/// Fast, zero-dependency 64-bit SplitMix/XorShift* PRNG for audio dithering.
#[derive(Debug, Clone)]
struct DitherRng {
    state: u64,
}

impl DitherRng {
    fn from_entropy() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self::with_seed(nanos ^ 0xA076_1D64_78BD_642F)
    }

    fn with_seed(seed: u64) -> Self {
        let s = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: s }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        // xorshift64* (Marsaglia / Vigna)
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform `f64` in `[0.0, 1.0)` using the top 53 mantissa bits.
    #[inline]
    fn next_unit_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }

    /// Exact TPDF noise in `(-1.0, 1.0)` from a SINGLE `next_u64()` call
    /// by subtracting the upper and lower 32-bit uniform variates.
    #[inline]
    fn next_tpdf_lsb(&mut self) -> f64 {
        const INV_2_32: f64 = 1.0 / 4_294_967_296.0;
        let r = self.next_u64();
        let hi = (r >> 32) as u32 as f64;
        let lo = (r as u32) as f64;
        (hi - lo) * INV_2_32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DitherMode {
    /// No dithering (pure rounding).
    None,
    /// Triangular Probability Density Function (2 LSB peak-to-peak in `(-1.0, 1.0)`).
    Tpdf,
    /// High-pass TPDF (1st-order noise-shaped difference `u[n] - u[n-1]` per stereo channel).
    HighPassTpdf,
}

/// Converts normalized `f64` audio (`[-1.0, 1.0]`) to packed `s16le` or `s24le` bytes
/// with optional TPDF / High-Pass TPDF dithering (`librespot` parity).
#[derive(Debug, Clone)]
pub struct PcmConverter {
    mode: DitherMode,
    rng: DitherRng,
    prev_hp_noise: [f64; 2],
    active_channel: usize,
}

impl PcmConverter {
    const SCALE_S16: f64 = 32_768.0; // 2^15
    const SCALE_S24: f64 = 8_388_608.0; // 2^23

    pub fn new(mode: DitherMode) -> Self {
        Self {
            mode,
            rng: DitherRng::from_entropy(),
            prev_hp_noise: [0.0; 2],
            active_channel: 0,
        }
    }

    pub fn with_seed(mode: DitherMode, seed: u64) -> Self {
        Self {
            mode,
            rng: DitherRng::with_seed(seed),
            prev_hp_noise: [0.0; 2],
            active_channel: 0,
        }
    }

    pub fn dither_mode(&self) -> DitherMode {
        self.mode
    }

    /// Generates one dither noise sample in LSB units (`(-1.0, 1.0)` for TPDF / HP-TPDF).
    #[inline]
    pub fn next_noise_lsb(&mut self) -> f64 {
        match self.mode {
            DitherMode::None => 0.0,
            DitherMode::Tpdf => {
                // Single-step 32+32 split xorshift64* -> exact TPDF on (-1, 1),
                // mean = 0, variance = 1/6, sigma = 0.40825 LSB.
                self.rng.next_tpdf_lsb()
            }
            DitherMode::HighPassTpdf => {
                let u = self.rng.next_unit_f64() - 0.5;
                let ch = self.active_channel;
                let hp = u - self.prev_hp_noise[ch];
                self.prev_hp_noise[ch] = u;
                self.active_channel ^= 1;
                hp
            }
        }
    }

    /// Converts a single normalized `f64` sample to `i16` with dithering and safe clamping.
    #[inline]
    pub fn sample_f64_to_i16(&mut self, sample: f64) -> i16 {
        if !sample.is_finite() {
            return 0;
        }
        let scaled = sample * Self::SCALE_S16 + self.next_noise_lsb();
        scaled.round().clamp(-Self::SCALE_S16, Self::SCALE_S16 - 1.0) as i16
    }

    /// Converts a single normalized `f64` sample to 24-bit signed integer (`[-2^23, 2^23 - 1]`).
    #[inline]
    pub fn sample_f64_to_i24(&mut self, sample: f64) -> i32 {
        if !sample.is_finite() {
            return 0;
        }
        let scaled = sample * Self::SCALE_S24 + self.next_noise_lsb();
        scaled.round().clamp(-Self::SCALE_S24, Self::SCALE_S24 - 1.0) as i32
    }

    /// Appends `s16le` bytes for `samples` into `out` (zero extra allocations if reserved).
    /// Hoists dither mode dispatch outside the loop and writes directly into pre-sized slice.
    pub fn f64_to_s16le_into(&mut self, samples: &[f64], out: &mut Vec<u8>) {
        if samples.is_empty() {
            return;
        }
        let start = out.len();
        let added_bytes = samples.len().saturating_mul(2);
        out.resize(start + added_bytes, 0);
        let dst = &mut out[start..];

        #[inline(always)]
        fn round_clamped_s16(scaled: f64) -> i16 {
            let clamped = scaled.clamp(-PcmConverter::SCALE_S16, PcmConverter::SCALE_S16 - 1.0);
            let adjusted = if clamped >= 0.0 {
                clamped + 0.5
            } else {
                clamped - 0.5
            };
            (adjusted as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16
        }

        match self.mode {
            DitherMode::None => {
                for (&s, slot) in samples.iter().zip(dst.chunks_exact_mut(2)) {
                    let q = if s.is_finite() {
                        round_clamped_s16(s * Self::SCALE_S16)
                    } else {
                        0
                    };
                    let b = q.to_le_bytes();
                    slot[0] = b[0];
                    slot[1] = b[1];
                }
            }
            DitherMode::Tpdf => {
                let rng = &mut self.rng;
                for (&s, slot) in samples.iter().zip(dst.chunks_exact_mut(2)) {
                    let q = if s.is_finite() {
                        round_clamped_s16(s * Self::SCALE_S16 + rng.next_tpdf_lsb())
                    } else {
                        0
                    };
                    let b = q.to_le_bytes();
                    slot[0] = b[0];
                    slot[1] = b[1];
                }
            }
            DitherMode::HighPassTpdf => {
                let rng = &mut self.rng;
                let prev = &mut self.prev_hp_noise;
                let mut ch = self.active_channel;
                for (&s, slot) in samples.iter().zip(dst.chunks_exact_mut(2)) {
                    let q = if s.is_finite() {
                        let u = rng.next_unit_f64() - 0.5;
                        let hp = u - prev[ch];
                        prev[ch] = u;
                        round_clamped_s16(s * Self::SCALE_S16 + hp)
                    } else {
                        0
                    };
                    ch ^= 1;
                    let b = q.to_le_bytes();
                    slot[0] = b[0];
                    slot[1] = b[1];
                }
                self.active_channel = ch;
            }
        }
    }

    pub fn f64_to_s16le(&mut self, samples: &[f64]) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples.len().saturating_mul(2));
        self.f64_to_s16le_into(samples, &mut out);
        out
    }

    /// Appends packed 3-byte `s24le` bytes for `samples` into `out`.
    pub fn f64_to_s24le_into(&mut self, samples: &[f64], out: &mut Vec<u8>) {
        if samples.is_empty() {
            return;
        }
        let start = out.len();
        out.resize(start + samples.len().saturating_mul(3), 0);
        let dst = &mut out[start..];
        for (&s, slot) in samples.iter().zip(dst.chunks_exact_mut(3)) {
            let q = self.sample_f64_to_i24(s);
            let b = q.to_le_bytes();
            slot[0] = b[0];
            slot[1] = b[1];
            slot[2] = b[2];
        }
    }

    pub fn f64_to_s24le(&mut self, samples: &[f64]) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples.len().saturating_mul(3));
        self.f64_to_s24le_into(samples, &mut out);
        out
    }
}

// ============================================================================
// Phase-Preserving 64-Tap Blackman-Windowed Polyphase Sinc Stereo Resampler
// (anti-aliasing low-pass filter aligned with `spotifast/src/resample.rs`,
//  with reusable scratch buffers for zero-alloc `process_s16le_into`)
// ============================================================================

/// 64 taps give a passband flat to ~19 kHz and strong stopband anti-aliasing attenuation.
const SINC_TAPS: usize = 64;
const SINC_HALF: usize = SINC_TAPS / 2;
/// Maximum `up` factor for precomputed polyphase table (1024 * 64 * 8 = 512 KB cap for webOS RAM).
const MAX_PRECOMPUTED_PHASES: usize = 1024;

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Computes `SINC_TAPS` Blackman-windowed sinc coefficients for a single fractional `offset` in `[0, 1)`,
/// normalized to unit DC gain, with anti-aliasing `cutoff = 0.475 * min(up / down, 1.0)`.
#[inline]
fn fill_sinc_phase_taps(offset: f64, cutoff: f64, out: &mut [f64; SINC_TAPS]) {
    let half = SINC_HALF as f64;
    let mut sum = 0.0f64;
    let mut k = 0usize;
    while k < SINC_TAPS {
        let u = offset + half - 1.0 - (k as f64);
        let x = u / half;
        let window = 0.42 + 0.5 * (PI * x).cos() + 0.08 * (2.0 * PI * x).cos();
        let angle = 2.0 * PI * cutoff * u;
        let sinc = if u == 0.0 { 1.0 } else { angle.sin() / angle };
        let tap = 2.0 * cutoff * sinc * window;
        out[k] = tap;
        sum += tap;
        k += 1;
    }
    if sum != 0.0 {
        let inv = 1.0 / sum;
        let mut j = 0usize;
        while j < SINC_TAPS {
            out[j] *= inv;
            j += 1;
        }
    }
}

fn build_sinc_kernel(up: usize, down: usize) -> Vec<f64> {
    let cutoff = 0.475 * (up as f64 / down as f64).min(1.0);
    let mut taps = Vec::with_capacity(up.saturating_mul(SINC_TAPS));
    let mut phase_buf = [0.0f64; SINC_TAPS];
    for phase in 0..up {
        let offset = (phase as f64) / (up as f64);
        fill_sinc_phase_taps(offset, cutoff, &mut phase_buf);
        taps.extend_from_slice(&phase_buf);
    }
    taps
}

/// 8-lane pairwise stereo dot product over `SINC_TAPS` frames (aligned with `spotifast/src/resample.rs`).
#[inline]
fn stereo_sinc_dot(reach: &[[f64; 2]], taps: &[f64]) -> [f64; 2] {
    let mut left = [0.0f64; 8];
    let mut right = [0.0f64; 8];

    let mut i = 0usize;
    while i + 8 <= SINC_TAPS {
        let r = &reach[i..i + 8];
        let t = &taps[i..i + 8];
        let mut lane = 0usize;
        while lane < 8 {
            let tv = t[lane];
            left[lane] += r[lane][0] * tv;
            right[lane] += r[lane][1] * tv;
            lane += 1;
        }
        i += 8;
    }
    let l = ((left[0] + left[4]) + (left[2] + left[6]))
        + ((left[1] + left[5]) + (left[3] + left[7]));
    let r = ((right[0] + right[4]) + (right[2] + right[6]))
        + ((right[1] + right[5]) + (right[3] + right[7]));
    [l, r]
}

/// Stereo sample-rate converter (e.g. 44.1 kHz <-> 48 kHz or arbitrary rates) using a
/// 64-tap Blackman-windowed polyphase sinc filter with exact rational phase tracking.
///
/// - Applies anti-aliasing low-pass cutoff `0.475 * min(to_hz / from_hz, 1.0)` on downsampling.
/// - Preserves history and fractional phase across arbitrary chunk boundaries so chunked
///   output is bit-for-bit identical to whole-buffer processing with zero boundary clicks.
/// - Reuses internal scratch buffers so `process_s16le_into` performs zero heap allocations
///   in steady state.
#[derive(Debug, Clone)]
pub struct SincStereoResampler {
    from_hz: u32,
    to_hz: u32,
    up: u64,
    down: u64,
    cutoff: f64,
    /// Precomputed `up * SINC_TAPS` polyphase table (empty when `up > MAX_PRECOMPUTED_PHASES`).
    taps: Vec<f64>,
    /// Interleaved stereo frames `[L, R]` keeping the 64-tap convolution context.
    history: Vec<[f64; 2]>,
    /// Index of the current output anchor frame in `history`.
    next: usize,
    /// Rational fractional phase `offset = phase / up` in `[0, 1)`.
    phase: u64,
    /// Reusable scratch buffer for `s16le -> f64` decoding (zero per-call allocation).
    scratch_f64_in: Vec<f64>,
    /// Reusable scratch buffer for resampled `f64` output (zero per-call allocation).
    scratch_f64_out: Vec<f64>,
}

/// Backwards-compatible alias pointing to the upgraded 64-tap Blackman-windowed sinc resampler.
pub type CubicStereoResampler = SincStereoResampler;

impl SincStereoResampler {
    pub fn new(from_hz: u32, to_hz: u32) -> Result<Self> {
        if from_hz == 0 || to_hz == 0 {
            return Err(Error::InvalidInput(
                "Resampler sample rates must be > 0".into(),
            ));
        }
        let g = gcd_u64(from_hz as u64, to_hz as u64);
        let up = (to_hz as u64) / g;
        let down = (from_hz as u64) / g;
        let cutoff = 0.475 * ((up as f64) / (down as f64)).min(1.0);
        let taps = if from_hz == to_hz || (up as usize) > MAX_PRECOMPUTED_PHASES {
            Vec::new()
        } else {
            build_sinc_kernel(up as usize, down as usize)
        };
        let history = vec![[0.0; 2]; SINC_HALF - 1];
        Ok(Self {
            from_hz,
            to_hz,
            up,
            down,
            cutoff,
            taps,
            history,
            next: SINC_HALF - 1,
            phase: 0,
            scratch_f64_in: Vec::new(),
            scratch_f64_out: Vec::new(),
        })
    }

    pub fn from_hz(&self) -> u32 {
        self.from_hz
    }

    pub fn to_hz(&self) -> u32 {
        self.to_hz
    }

    pub fn is_passthrough(&self) -> bool {
        self.from_hz == self.to_hz
    }

    /// Pre-reserves internal history and scratch buffers for chunks up to `max_in_frames` stereo
    /// frames so subsequent `process_into` / `process_s16le_into` calls allocate zero heap memory.
    pub fn reserve(&mut self, max_in_frames: usize) {
        let needed_history = SINC_TAPS + 1 + max_in_frames;
        if self.history.capacity() < needed_history {
            let extra = needed_history - self.history.len();
            self.history.reserve(extra);
        }
        let needed_in = max_in_frames.saturating_mul(2);
        if self.scratch_f64_in.capacity() < needed_in {
            let extra = needed_in - self.scratch_f64_in.len();
            self.scratch_f64_in.reserve(extra);
        }
        let est_out_frames = ((max_in_frames as u64) * self.up / self.down) as usize + 4;
        let needed_out = est_out_frames.saturating_mul(2);
        if self.scratch_f64_out.capacity() < needed_out {
            let extra = needed_out - self.scratch_f64_out.len();
            self.scratch_f64_out.reserve(extra);
        }
    }

    /// Resets filter history and rational phase without deallocating scratch capacity (called on seek).
    pub fn reset(&mut self) {
        self.history.clear();
        self.history.resize(SINC_HALF - 1, [0.0; 2]);
        self.next = SINC_HALF - 1;
        self.phase = 0;
        self.scratch_f64_in.clear();
        self.scratch_f64_out.clear();
    }

    /// Resamples interleaved stereo `f64` frames and appends output into `out`.
    pub fn process_into(&mut self, stereo_in: &[f64], out: &mut Vec<f64>) {
        if stereo_in.len() < 2 {
            return;
        }
        if self.is_passthrough() {
            let aligned = stereo_in.len() - (stereo_in.len() % 2);
            out.extend_from_slice(&stereo_in[..aligned]);
            return;
        }

        let in_frames = stereo_in.len() / 2;
        self.history.reserve(in_frames);
        for pair in stereo_in.chunks_exact(2) {
            self.history.push([pair[0], pair[1]]);
        }

        let use_table = !self.taps.is_empty();
        let mut dynamic_taps = [0.0f64; SINC_TAPS];

        while self.next + SINC_HALF < self.history.len() {
            let start = self.next + 1 - SINC_HALF;
            let reach = &self.history[start..start + SINC_TAPS];
            let frame = if use_table {
                let p = self.phase as usize;
                let phase_taps = &self.taps[p * SINC_TAPS..(p + 1) * SINC_TAPS];
                stereo_sinc_dot(reach, phase_taps)
            } else {
                let offset = (self.phase as f64) / (self.up as f64);
                fill_sinc_phase_taps(offset, self.cutoff, &mut dynamic_taps);
                stereo_sinc_dot(reach, &dynamic_taps)
            };

            out.push(frame[0]);
            out.push(frame[1]);

            let pos = self.phase + self.down;
            self.next += (pos / self.up) as usize;
            self.phase = pos % self.up;
        }

        // Keep only the tail frames required by the next output sample.
        let keep_from = (self.next + 1 - SINC_HALF).min(self.history.len());
        if keep_from > 0 {
            self.history.drain(..keep_from);
            self.next -= keep_from;
        }
    }

    /// Resamples interleaved stereo `f64` frames into a freshly allocated `Vec<f64>`.
    pub fn process(&mut self, stereo_in: &[f64]) -> Vec<f64> {
        let in_frames = stereo_in.len() / 2;
        let est_frames = ((in_frames as u64) * self.up / self.down) as usize + 4;
        let mut out = Vec::with_capacity(est_frames * 2);
        self.process_into(stereo_in, &mut out);
        out
    }

    /// Resamples interleaved stereo `s16le` PCM bytes into `out` using internal reusable scratch
    /// buffers (zero intermediate allocations once warmed up or after `reserve()`).
    pub fn process_s16le_into(
        &mut self,
        pcm_in: &[u8],
        converter: &mut PcmConverter,
        out: &mut Vec<u8>,
    ) {
        if self.is_passthrough() {
            let aligned = pcm_in.len() - (pcm_in.len() % 4);
            out.extend_from_slice(&pcm_in[..aligned]);
            return;
        }
        const INV_I16: f64 = 1.0 / 32_768.0;

        self.scratch_f64_in.clear();
        self.scratch_f64_out.clear();

        let in_frames = pcm_in.len() / 4;
        if in_frames == 0 {
            return;
        }
        let in_samples = in_frames * 2;
        if self.scratch_f64_in.capacity() < in_samples {
            self.scratch_f64_in.reserve(in_samples);
        }
        for frame in pcm_in.chunks_exact(4) {
            let l = (i16::from_le_bytes([frame[0], frame[1]]) as f64) * INV_I16;
            let r = (i16::from_le_bytes([frame[2], frame[3]]) as f64) * INV_I16;
            self.scratch_f64_in.push(l);
            self.scratch_f64_in.push(r);
        }

        // Process directly from `scratch_f64_in` into `scratch_f64_out` without cloning.
        let mut scratch_in = std::mem::take(&mut self.scratch_f64_in);
        let mut scratch_out = std::mem::take(&mut self.scratch_f64_out);
        self.process_into(&scratch_in, &mut scratch_out);
        converter.f64_to_s16le_into(&scratch_out, out);
        scratch_in.clear();
        scratch_out.clear();
        self.scratch_f64_in = scratch_in;
        self.scratch_f64_out = scratch_out;
    }

    /// Resamples interleaved stereo `s16le` PCM bytes to `s16le` PCM bytes with TPDF dithering,
    /// reusing internal scratch buffers without intermediate `Vec` allocations.
    pub fn process_s16le(&mut self, pcm_in: &[u8], converter: &mut PcmConverter) -> Vec<u8> {
        let in_frames = pcm_in.len() / 4;
        let est_frames = ((in_frames as u64) * self.up / self.down) as usize + 4;
        let mut out = Vec::with_capacity(est_frames * 4);
        self.process_s16le_into(pcm_in, converter, &mut out);
        out
    }
}

// ============================================================================
// PlaybackClockSync (Smooth Drift Slew < 250ms, Instant Snap >= 250ms,
// Backward Network Jitter Protection 1..=50ms)
// ============================================================================

/// Default threshold at or above which clock discrepancy snaps immediately instead of slewing.
pub const DEFAULT_CLOCK_SNAP_THRESHOLD_MS: u32 = 250;
/// Default backward jitter window (ms) ignored while actively playing to avoid micro-rewinds.
pub const DEFAULT_BACKWARD_JITTER_GUARD_MS: u32 = 50;
/// Maximum clock slew adjustment rate (5% speed nudge = 50 ms correction per 1 s of playback).
const MAX_SLEW_NUMERATOR: i64 = 5;
const MAX_SLEW_DENOMINATOR: i64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
    /// Local and external clocks agree within 0 ms.
    InSync,
    /// Small backward network jitter (`1..=50 ms`) ignored to keep local clock monotonic.
    JitterIgnored { backward_ms: u32 },
    /// Small drift (`< 250 ms`) absorbed smoothly via playback rate slew.
    Slewing { drift_ms: i64 },
    /// Large drift (`>= 250 ms`) or explicit seek applied immediately.
    Snapped { from_ms: u32, to_ms: u32 },
}

/// Synchronizes local 60fps playback position with external server/hardware clocks:
/// - Smoothly slews small drifts (`< 250 ms`) without audible/visual jumps.
/// - Snaps immediately on seek or drift `>= 250 ms`.
/// - Protects against `1..=50 ms` backward network jitter while playing.
#[derive(Debug, Clone)]
pub struct PlaybackClockSync {
    anchor_pos_ms: u32,
    anchor_epoch_ms: u64,
    duration_ms: u32,
    playing: bool,
    /// Remaining signed drift (ms) being gradually slewed into `anchor_pos_ms`.
    pending_slew_ms: i64,
    snap_threshold_ms: u32,
    backward_jitter_guard_ms: u32,
}

impl Default for PlaybackClockSync {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackClockSync {
    pub fn new() -> Self {
        Self::with_thresholds(
            DEFAULT_CLOCK_SNAP_THRESHOLD_MS,
            DEFAULT_BACKWARD_JITTER_GUARD_MS,
        )
    }

    pub fn with_thresholds(snap_threshold_ms: u32, backward_jitter_guard_ms: u32) -> Self {
        Self {
            anchor_pos_ms: 0,
            anchor_epoch_ms: 0,
            duration_ms: 0,
            playing: false,
            pending_slew_ms: 0,
            snap_threshold_ms: snap_threshold_ms.max(1),
            backward_jitter_guard_ms,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    pub fn pending_slew_ms(&self) -> i64 {
        self.pending_slew_ms
    }

    pub fn set_duration_ms(&mut self, duration_ms: u32) {
        self.duration_ms = duration_ms;
    }

    /// Freezes or resumes local clock progression at `now_ms`.
    pub fn set_playing(&mut self, playing: bool, now_ms: u64) {
        let cur = self.position_ms(now_ms);
        self.anchor_pos_ms = cur;
        self.anchor_epoch_ms = now_ms;
        self.playing = playing;
        if !playing {
            self.pending_slew_ms = 0;
        }
    }

    /// Immediately snaps the clock to `pos_ms` (e.g. user seek or track switch) and clears slew.
    pub fn on_seek(&mut self, pos_ms: u32, now_ms: u64) -> SyncAction {
        let from_ms = self.position_ms(now_ms);
        let to_ms = self.clamp_to_duration(pos_ms);
        self.anchor_pos_ms = to_ms;
        self.anchor_epoch_ms = now_ms;
        self.pending_slew_ms = 0;
        SyncAction::Snapped { from_ms, to_ms }
    }

    /// Updates `duration_ms` BEFORE clamping and immediately snaps the clock to `position_ms`.
    ///
    /// Use this on track switches or when seeking into a track with a new duration so the
    /// target position is never erroneously clamped against the previous track's shorter duration.
    pub fn on_seek_with_duration(
        &mut self,
        position_ms: u64,
        duration_ms: u64,
        now_ms: u64,
    ) -> SyncAction {
        let from_ms = self.position_ms(now_ms);
        self.duration_ms = duration_ms.min(u32::MAX as u64) as u32;
        let clamped_pos = position_ms.min(u32::MAX as u64) as u32;
        let to_ms = self.clamp_to_duration(clamped_pos);
        self.anchor_pos_ms = to_ms;
        self.anchor_epoch_ms = now_ms;
        self.pending_slew_ms = 0;
        SyncAction::Snapped { from_ms, to_ms }
    }

    /// Reconciles local playback clock against an external/server/hardware `external_pos_ms`.
    pub fn reconcile(
        &mut self,
        external_pos_ms: u32,
        now_ms: u64,
        duration_ms: u32,
    ) -> SyncAction {
        if duration_ms > 0 {
            self.duration_ms = duration_ms;
        }
        let target_ms = self.clamp_to_duration(external_pos_ms);
        let local_ms = self.advance_internal(now_ms);

        let diff = (target_ms as i64) - (local_ms as i64);
        if diff == 0 {
            self.pending_slew_ms = 0;
            return SyncAction::InSync;
        }

        // Guard against small backward jumps (1..=50 ms) caused by network jitter while playing.
        if self.playing && diff < 0 && (-diff) <= (self.backward_jitter_guard_ms as i64) {
            return SyncAction::JitterIgnored {
                backward_ms: (-diff) as u32,
            };
        }

        let abs_diff = diff.abs() as u32;
        if !self.playing || abs_diff >= self.snap_threshold_ms {
            self.anchor_pos_ms = target_ms;
            self.anchor_epoch_ms = now_ms;
            self.pending_slew_ms = 0;
            return SyncAction::Snapped {
                from_ms: local_ms,
                to_ms: target_ms,
            };
        }

        // Small discrepancy (< 250 ms) while playing: slew smoothly over subsequent frames.
        self.pending_slew_ms = diff;
        SyncAction::Slewing { drift_ms: diff }
    }

    /// Computes the current playback position at `now_ms`, applying bounded slew when active.
    pub fn position_ms(&self, now_ms: u64) -> u32 {
        if !self.playing {
            return self.clamp_to_duration(self.anchor_pos_ms);
        }
        let elapsed = now_ms.saturating_sub(self.anchor_epoch_ms) as i64;
        let slew_applied = self.compute_slew_step(elapsed);
        let raw = (self.anchor_pos_ms as i64)
            .saturating_add(elapsed)
            .saturating_add(slew_applied);
        // Never go backward below anchor_pos_ms during forward playback.
        let monotonic = raw.max(self.anchor_pos_ms as i64) as u32;
        self.clamp_to_duration(monotonic)
    }

    /// Advances internal anchor up to `now_ms` and consumes the applied portion of `pending_slew_ms`.
    fn advance_internal(&mut self, now_ms: u64) -> u32 {
        if !self.playing {
            return self.clamp_to_duration(self.anchor_pos_ms);
        }
        let elapsed = now_ms.saturating_sub(self.anchor_epoch_ms) as i64;
        let slew_applied = self.compute_slew_step(elapsed);
        let raw = (self.anchor_pos_ms as i64)
            .saturating_add(elapsed)
            .saturating_add(slew_applied);
        let pos = self.clamp_to_duration(raw.max(self.anchor_pos_ms as i64) as u32);
        self.anchor_pos_ms = pos;
        self.anchor_epoch_ms = now_ms;
        self.pending_slew_ms -= slew_applied;
        pos
    }

    #[inline]
    fn compute_slew_step(&self, elapsed_ms: i64) -> i64 {
        if self.pending_slew_ms == 0 || elapsed_ms <= 0 {
            return 0;
        }
        let max_adjust = (elapsed_ms * MAX_SLEW_NUMERATOR) / MAX_SLEW_DENOMINATOR;
        if max_adjust <= 0 {
            return 0;
        }
        if self.pending_slew_ms > 0 {
            self.pending_slew_ms.min(max_adjust)
        } else {
            self.pending_slew_ms.max(-max_adjust)
        }
    }

    #[inline]
    fn clamp_to_duration(&self, pos_ms: u32) -> u32 {
        if self.duration_ms > 0 {
            pos_ms.min(self.duration_ms)
        } else {
            pos_ms
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_wav(
        format_tag: u16,
        channels: u16,
        sample_rate: u32,
        bits_per_sample: u16,
        extra_chunk: Option<(&[u8; 4], &[u8])>,
        data: &[u8],
    ) -> Vec<u8> {
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);

        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");

        if let Some((tag, payload)) = extra_chunk {
            body.extend_from_slice(tag);
            body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            body.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                body.push(0);
            }
        }

        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&format_tag.to_le_bytes());
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&sample_rate.to_le_bytes());
        body.extend_from_slice(&byte_rate.to_le_bytes());
        body.extend_from_slice(&block_align.to_le_bytes());
        body.extend_from_slice(&bits_per_sample.to_le_bytes());

        body.extend_from_slice(b"data");
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(data);

        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn test_detect_audio_format_magic_bytes() {
        assert_eq!(
            detect_audio_format(b"RIFF\x24\x00\x00\x00WAVEfmt "),
            AudioContainerFormat::Wav
        );
        assert_eq!(
            detect_audio_format(b"OggS\x00\x02"),
            AudioContainerFormat::OggVorbis
        );
        assert_eq!(
            detect_audio_format(b"fLaC\x00\x00\x00\x22"),
            AudioContainerFormat::Flac
        );
        assert_eq!(
            detect_audio_format(b"ID3\x04\x00\x00"),
            AudioContainerFormat::Mp3
        );
        assert_eq!(
            detect_audio_format(&[0xFF, 0xFB, 0x90, 0x00]),
            AudioContainerFormat::Mp3
        );
        assert_eq!(
            detect_audio_format(&[0xFF, 0xF1, 0x50, 0x80]),
            AudioContainerFormat::AacAdts
        );
        assert_eq!(
            detect_audio_format(b"\x00\x00\x00\x18ftypM4A "),
            AudioContainerFormat::Mp4M4a
        );
        assert_eq!(detect_audio_format(b"hi"), AudioContainerFormat::Unknown);
        assert_eq!(detect_audio_format(b""), AudioContainerFormat::Unknown);
    }

    #[test]
    fn test_wav_decoder_8_16_24_32_and_f32_with_mono_upmix_and_bounds_safety() {
        // 1. 8-bit unsigned mono with odd-sized JUNK chunk -> stereo upmix
        let wav8 = build_wav(1, 1, 44_100, 8, Some((b"JUNK", b"abc")), &[128, 192, 64]);
        let (h8, s8) = WavDecoder::decode_to_stereo_f64(&wav8).unwrap();
        assert_eq!(h8.sample_rate, 44_100);
        assert_eq!(h8.channels, 1);
        assert_eq!(h8.total_frames(), 3);
        assert_eq!(s8.len(), 6);
        assert!((s8[0] - 0.0).abs() < 1e-9 && s8[0] == s8[1]);
        assert!((s8[2] - 0.5).abs() < 1e-9 && s8[2] == s8[3]);
        assert!((s8[4] + 0.5).abs() < 1e-9 && s8[4] == s8[5]);

        // 2. 16-bit signed stereo
        let mut d16 = Vec::new();
        d16.extend_from_slice(&16_384i16.to_le_bytes());
        d16.extend_from_slice(&(-16_384i16).to_le_bytes());
        let wav16 = build_wav(1, 2, 48_000, 16, None, &d16);
        let (h16, s16) = WavDecoder::decode_to_stereo_f64(&wav16).unwrap();
        assert_eq!(h16.sample_rate, 48_000);
        assert!((s16[0] - 0.5).abs() < 1e-9);
        assert!((s16[1] + 0.5).abs() < 1e-9);

        // 3. 24-bit signed stereo (+0.5 = 4_194_304, -0.5 = -4_194_304)
        let pos24 = 4_194_304i32.to_le_bytes();
        let neg24 = (-4_194_304i32).to_le_bytes();
        let d24 = [pos24[0], pos24[1], pos24[2], neg24[0], neg24[1], neg24[2]];
        let wav24 = build_wav(1, 2, 48_000, 24, None, &d24);
        let (_, s24) = WavDecoder::decode_to_stereo_f64(&wav24).unwrap();
        assert!((s24[0] - 0.5).abs() < 1e-6);
        assert!((s24[1] + 0.5).abs() < 1e-6);

        // 4. 32-bit signed stereo
        let mut d32 = Vec::new();
        d32.extend_from_slice(&(1_073_741_824i32).to_le_bytes());
        d32.extend_from_slice(&(-1_073_741_824i32).to_le_bytes());
        let wav32 = build_wav(1, 2, 44_100, 32, None, &d32);
        let (_, s32) = WavDecoder::decode_to_stereo_f64(&wav32).unwrap();
        assert!((s32[0] - 0.5).abs() < 1e-9);
        assert!((s32[1] + 0.5).abs() < 1e-9);

        // 5. 32-bit IEEE float stereo (including NaN clamping safety)
        let mut df32 = Vec::new();
        df32.extend_from_slice(&0.25f32.to_le_bytes());
        df32.extend_from_slice(&f32::NAN.to_le_bytes());
        let wavf32 = build_wav(3, 2, 48_000, 32, None, &df32);
        let (_, sf32) = WavDecoder::decode_to_stereo_f64(&wavf32).unwrap();
        assert!((sf32[0] - 0.25).abs() < 1e-6);
        assert_eq!(sf32[1], 0.0);

        // 6. Truncated / malformed WAV returns Err without panicking
        assert!(WavDecoder::parse(&wav16[..wav16.len() - 2]).is_err());
        assert!(WavDecoder::parse(b"RIFF\x00\x00\x00\x00WAVE").is_err());
        assert!(WavDecoder::parse(b"not a wav").is_err());
    }

    #[test]
    fn test_tpdf_dither_distribution_and_s16_s24_conversion() {
        let mut conv = PcmConverter::with_seed(DitherMode::Tpdf, 0x1234_5678_9ABC_DEF0);
        let n = 50_000usize;
        let mut sum = 0.0f64;
        let mut sum_sq = 0.0f64;
        for _ in 0..n {
            let x = conv.next_noise_lsb();
            assert!(x > -1.0 && x < 1.0, "TPDF sample out of (-1, 1): {}", x);
            sum += x;
            sum_sq += x * x;
        }
        let mean = sum / (n as f64);
        let variance = sum_sq / (n as f64) - mean * mean;
        // Theoretical TPDF on (-1, 1): mean = 0.0, variance = 1/6 ≈ 0.1667
        assert!(mean.abs() < 0.01, "TPDF mean drift: {}", mean);
        assert!(
            (variance - (1.0 / 6.0)).abs() < 0.01,
            "TPDF variance {} vs theoretical 0.1667",
            variance
        );

        // Conversion clamping at ±1.0 full scale for both s16le and s24le
        let mut conv_none = PcmConverter::new(DitherMode::None);
        let s16 = conv_none.f64_to_s16le(&[1.0, -1.0, 0.5, f64::NAN]);
        assert_eq!(i16::from_le_bytes([s16[0], s16[1]]), 32_767);
        assert_eq!(i16::from_le_bytes([s16[2], s16[3]]), -32_768);
        assert_eq!(i16::from_le_bytes([s16[4], s16[5]]), 16_384);
        assert_eq!(i16::from_le_bytes([s16[6], s16[7]]), 0);

        let s24 = conv_none.f64_to_s24le(&[1.0, -1.0]);
        assert_eq!(s24.len(), 6);
        assert_eq!(&s24[0..3], &[0xFF, 0xFF, 0x7F]);
        assert_eq!(&s24[3..6], &[0x00, 0x00, 0x80]);

        let mut hp = PcmConverter::with_seed(DitherMode::HighPassTpdf, 42);
        for _ in 0..1_000 {
            let v = hp.next_noise_lsb();
            assert!(v >= -1.0 && v <= 1.0);
        }
    }

    fn stereo_sine(freq_hz: f64, sample_rate: u32, frames: usize) -> Vec<f64> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = 0.5 * (2.0 * PI * freq_hz * (i as f64) / (sample_rate as f64)).sin();
            out.push(s);
            out.push(-s);
        }
        out
    }

    #[test]
    fn test_sinc_stereo_resampler_44100_48000_pitch_antialiasing_and_chunk_invariance() {
        // 1. 44.1 kHz -> 48 kHz preserves 1000 Hz sine wave accurately
        let input_up = stereo_sine(1_000.0, 44_100, 44_100);
        let mut up = SincStereoResampler::new(44_100, 48_000).unwrap();
        let out_up = up.process(&input_up);
        let out_frames = out_up.len() / 2;
        assert!(
            (out_frames as i64 - 48_000).abs() <= 64,
            "expected ~48000 frames, got {}",
            out_frames
        );
        let mut max_err = 0.0f64;
        for n in 200..(out_frames - 200) {
            let t = (n as f64) / 48_000.0;
            let ideal = 0.5 * (2.0 * PI * 1_000.0 * t).sin();
            max_err = max_err.max((out_up[2 * n] - ideal).abs());
            assert!((out_up[2 * n] + out_up[2 * n + 1]).abs() < 1e-12);
        }
        assert!(max_err < 0.001, "44.1->48kHz sinc error too high: {}", max_err);

        // 2. 48 kHz -> 44.1 kHz preserves 1000 Hz passband AND suppresses ultrasonic 23 kHz (>22.05 kHz Nyquist)!
        let input_dn = stereo_sine(1_000.0, 48_000, 48_000);
        let mut dn = SincStereoResampler::new(48_000, 44_100).unwrap();
        let out_dn = dn.process(&input_dn);
        let dn_frames = out_dn.len() / 2;
        let mut max_err_dn = 0.0f64;
        for n in 200..(dn_frames - 200) {
            let t = (n as f64) / 44_100.0;
            let ideal = 0.5 * (2.0 * PI * 1_000.0 * t).sin();
            max_err_dn = max_err_dn.max((out_dn[2 * n] - ideal).abs());
        }
        assert!(
            max_err_dn < 0.001,
            "48->44.1kHz sinc passband error too high: {}",
            max_err_dn
        );

        // Anti-aliasing test: 23.0 kHz tone at 48 kHz (above 44.1 kHz Nyquist = 22.05 kHz)
        // MUST be strongly attenuated (Catmull-Rom would alias it at almost full amplitude!).
        let ultrasonic = stereo_sine(23_000.0, 48_000, 16_000);
        let mut aa = SincStereoResampler::new(48_000, 44_100).unwrap();
        let out_aa = aa.process(&ultrasonic);
        let aa_frames = out_aa.len() / 2;
        let mut peak_alias = 0.0f64;
        for n in 200..(aa_frames - 200) {
            peak_alias = peak_alias.max(out_aa[2 * n].abs());
        }
        // Input amplitude is 0.5; 64-tap Blackman-sinc attenuates > 40 dB (peak < 0.005)
        assert!(
            peak_alias < 0.005,
            "Anti-aliasing failed for 23 kHz -> 44.1 kHz: peak alias = {}",
            peak_alias
        );

        // 3. Chunk invariance: feeding arbitrary small chunk sizes MUST be bit-for-bit identical
        let signal = stereo_sine(440.0, 44_100, 12_000);
        let whole = SincStereoResampler::new(44_100, 48_000)
            .unwrap()
            .process(&signal);
        let mut chunked_rs = SincStereoResampler::new(44_100, 48_000).unwrap();
        let mut chunked_out = Vec::new();
        let mut pos = 0usize;
        let sizes = [2usize, 6, 14, 100, 322, 4, 1024, 18];
        let mut si = 0usize;
        while pos < signal.len() {
            let end = (pos + sizes[si % sizes.len()]).min(signal.len());
            chunked_rs.process_into(&signal[pos..end], &mut chunked_out);
            pos = end;
            si += 1;
        }
        assert_eq!(chunked_out, whole, "chunk boundary discontinuity detected!");

        // 4. Zero-alloc steady state on `process_s16le_into` after `reserve()`
        let mut pcm_in = Vec::with_capacity(512 * 4);
        for i in 0..512 {
            let s = ((0.5 * (2.0 * PI * 440.0 * (i as f64) / 44_100.0).sin()) * 32_767.0) as i16;
            pcm_in.extend_from_slice(&s.to_le_bytes());
            pcm_in.extend_from_slice(&s.to_le_bytes());
        }
        let mut rs = SincStereoResampler::new(44_100, 48_000).unwrap();
        rs.reserve(512);
        let cap_in = rs.scratch_f64_in.capacity();
        let cap_out = rs.scratch_f64_out.capacity();
        let mut conv = PcmConverter::with_seed(DitherMode::Tpdf, 99);
        let mut pcm_out = Vec::with_capacity(4096);
        for _ in 0..10 {
            pcm_out.clear();
            rs.process_s16le_into(&pcm_in, &mut conv, &mut pcm_out);
            assert!(!pcm_out.is_empty());
        }
        // Scratch capacities did not grow after reserve -> zero intermediate reallocations!
        assert_eq!(rs.scratch_f64_in.capacity(), cap_in);
        assert_eq!(rs.scratch_f64_out.capacity(), cap_out);
    }

    #[test]
    fn test_playback_clock_sync_slew_snap_backward_jitter_and_seek_with_duration() {
        let mut clock = PlaybackClockSync::new();
        clock.set_duration_ms(180_000);
        clock.on_seek(10_000, 1_000);
        clock.set_playing(true, 1_000);

        // 1. After 1000 ms, local clock is at 11_000 ms.
        assert_eq!(clock.position_ms(2_000), 11_000);

        // 2. Small backward network jitter (-35 ms -> 10_965 ms) is ignored while playing!
        let act_jitter = clock.reconcile(10_965, 2_000, 180_000);
        assert_eq!(act_jitter, SyncAction::JitterIgnored { backward_ms: 35 });
        assert_eq!(clock.position_ms(2_000), 11_000);

        // 3. Moderate forward drift (+120 ms < 250 ms -> 11_120 ms) triggers smooth slew, NOT snap!
        let act_slew = clock.reconcile(11_120, 2_000, 180_000);
        assert_eq!(act_slew, SyncAction::Slewing { drift_ms: 120 });
        assert_eq!(clock.position_ms(2_000), 11_000);
        // After 1000 ms, 5% slew absorbs 50 ms -> 11_000 + 1_000 + 50 = 12_050 ms
        assert_eq!(clock.position_ms(3_000), 12_050);
        // After 3000 ms total, all 120 ms drift is smoothly absorbed -> 11_000 + 3_000 + 120 = 14_120 ms
        assert_eq!(clock.position_ms(5_000), 14_120);

        // 4. Large discrepancy (>= 250 ms) snaps immediately!
        let act_snap = clock.reconcile(45_000, 5_000, 180_000);
        assert_eq!(
            act_snap,
            SyncAction::Snapped {
                from_ms: 14_120,
                to_ms: 45_000
            }
        );
        assert_eq!(clock.position_ms(5_000), 45_000);
        assert_eq!(clock.pending_slew_ms(), 0);

        // 5. `on_seek_with_duration` updates duration BEFORE clamping (e.g. switching from 180s
        //    track to 300s track and seeking to 250s must NOT clamp to old 180s duration!).
        let act_dur = clock.on_seek_with_duration(250_000, 300_000, 6_000);
        assert_eq!(
            act_dur,
            SyncAction::Snapped {
                from_ms: 46_000,
                to_ms: 250_000
            }
        );
        assert_eq!(clock.duration_ms(), 300_000);
        assert_eq!(clock.position_ms(6_000), 250_000);
        // Seeking past the new duration still clamps cleanly to 300_000 ms.
        let act_clamp = clock.on_seek_with_duration(350_000, 300_000, 7_000);
        assert_eq!(
            act_clamp,
            SyncAction::Snapped {
                from_ms: 251_000,
                to_ms: 300_000
            }
        );
    }
}
