//! `spotirust-audio`: Pluggable audio playback engine for SpotiRust on LG webOS 3.5+ and desktop.

pub mod backend;
pub mod decoder;
pub mod engine;
pub mod webos;

pub use backend::{AudioBackend, AudioQuality, HeadlessAudioBackend};
pub use decoder::{
    detect_audio_format, AudioContainerFormat, CubicStereoResampler, DitherMode, PcmConverter,
    PlaybackClockSync, SincStereoResampler, SyncAction, WavDecoder, WavHeader, WavSampleFormat,
};
pub use engine::{
    compute_replay_gain, AudioEngine, AudioEvent, MAX_RECOVERY_ATTEMPTS, STALL_THRESHOLD_MS,
};
pub use webos::{scale_pcm_s16le, WebOsAudioBackend, WebOsPipelineKind};
