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

#[cfg(test)]
mod bench_and_alloc_tests {
    use super::*;
    use crate::engine::{BufferWatermarks, PcmRingBuffer, SoftKneeLimiter, VolumeRamp};
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::time::Instant;

    struct CountingAllocator;

    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static ALLOC_CALLS: Cell<usize> = const { Cell::new(0) };
        static ALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
    }

    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if COUNTING.with(|c| c.get()) {
                ALLOC_CALLS.with(|c| c.set(c.get() + 1));
                ALLOC_BYTES.with(|b| b.set(b.get() + layout.size()));
            }
            System.alloc(layout)
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout)
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if COUNTING.with(|c| c.get()) {
                ALLOC_CALLS.with(|c| c.set(c.get() + 1));
                ALLOC_BYTES.with(|b| b.set(b.get() + new_size));
            }
            System.realloc(ptr, layout, new_size)
        }
    }

    #[global_allocator]
    static GLOBAL_ALLOC: CountingAllocator = CountingAllocator;

    fn measure_allocs<F: FnOnce()>(f: F) -> (usize, usize) {
        ALLOC_CALLS.with(|c| c.set(0));
        ALLOC_BYTES.with(|b| b.set(0));
        COUNTING.with(|c| c.set(true));
        f();
        COUNTING.with(|c| c.set(false));
        let calls = ALLOC_CALLS.with(|c| c.get());
        let bytes = ALLOC_BYTES.with(|b| b.get());
        (calls, bytes)
    }

    #[test]
    fn bench_audio_hot_pipeline_throughput_and_zero_allocs() {
        // 200 chunks x 2048 stereo frames = 409,600 frames (~9.29s @ 44.1 kHz) = 1,638,400 bytes
        const FRAMES_PER_CHUNK: usize = 2048;
        const CHUNKS: usize = 200;
        const SAMPLES_PER_CHUNK: usize = FRAMES_PER_CHUNK * 2;
        const BYTES_PER_CHUNK: usize = FRAMES_PER_CHUNK * 4;
        const TOTAL_FRAMES: usize = FRAMES_PER_CHUNK * CHUNKS;
        const TOTAL_BYTES: usize = BYTES_PER_CHUNK * CHUNKS;

        // Typical music signal (~-6 dBFS = 0.45 peak)
        let mut f64_chunk: Vec<f64> = (0..SAMPLES_PER_CHUNK)
            .map(|i| {
                let t = (i as f64) * 0.0314159;
                0.45 * t.sin()
            })
            .collect();
        let mut s16_buf = Vec::with_capacity(BYTES_PER_CHUNK);

        // 1. PcmConverter::f64_to_s16le_into (TPDF)
        let mut converter = PcmConverter::with_seed(DitherMode::Tpdf, 0xCAFE_BABE);
        let t0 = Instant::now();
        let (conv_allocs, conv_bytes) = measure_allocs(|| {
            for _ in 0..CHUNKS {
                s16_buf.clear();
                converter.f64_to_s16le_into(&f64_chunk, &mut s16_buf);
            }
        });
        let conv_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let conv_mb_s = (TOTAL_BYTES as f64 / (1024.0 * 1024.0)) / (conv_ms / 1000.0);

        // 2. SoftKneeLimiter::process_f64
        let mut limiter = SoftKneeLimiter::new(44_100.0);
        let t0 = Instant::now();
        let (lim_f64_allocs, _) = measure_allocs(|| {
            for _ in 0..CHUNKS {
                limiter.process_f64(&mut f64_chunk, 1.0);
            }
        });
        let lim_f64_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let lim_f64_frames_ms = TOTAL_FRAMES as f64 / lim_f64_ms;

        // 3. SoftKneeLimiter::process_s16le
        let mut limiter_s16 = SoftKneeLimiter::new(44_100.0);
        let t0 = Instant::now();
        let (lim_s16_allocs, _) = measure_allocs(|| {
            for _ in 0..CHUNKS {
                limiter_s16.process_s16le(&mut s16_buf, 1.0, 1.0);
            }
        });
        let lim_s16_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let lim_s16_frames_ms = TOTAL_FRAMES as f64 / lim_s16_ms;

        // 4. VolumeRamp::apply_s16le (steady 0.5) & scale_pcm_s16le
        let mut ramp = VolumeRamp::new(44_100, 30, 0.5);
        let t0 = Instant::now();
        let (vol_allocs, _) = measure_allocs(|| {
            for _ in 0..CHUNKS {
                ramp.apply_s16le(&mut s16_buf);
            }
        });
        let vol_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let vol_mb_s = (TOTAL_BYTES as f64 / (1024.0 * 1024.0)) / (vol_ms / 1000.0);

        let (scale_allocs, _) = measure_allocs(|| {
            for _ in 0..10 {
                scale_pcm_s16le(&mut s16_buf, 0.5);
            }
        });

        // 5. PcmRingBuffer push + pop_into throughput (2000 x 8192 B = 16.38 MB)
        let mut rb = PcmRingBuffer::new(BufferWatermarks::for_sample_rate(44_100));
        let mut drain = vec![0u8; BYTES_PER_CHUNK];
        let rb_iters = CHUNKS * 10;
        let t0 = Instant::now();
        let (rb_allocs, _) = measure_allocs(|| {
            for _ in 0..rb_iters {
                let w = rb.push(&s16_buf);
                let r = rb.pop_into(&mut drain[..w]);
                debug_assert_eq!(w, r);
            }
        });
        let rb_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let rb_mb_s =
            ((BYTES_PER_CHUNK * rb_iters) as f64 / (1024.0 * 1024.0)) / (rb_ms / 1000.0);

        // 6. WebOsAudioBackend::feed_pcm (volume = 0.5, steady state after warmup)
        let mut backend = WebOsAudioBackend::new("com.spotirust.bench");
        backend
            .load_stream("pcm://bench", AudioQuality::High320)
            .unwrap();
        backend.play().unwrap();
        backend.set_volume(0.5).unwrap();
        // Warmup so desktop pcm_sink_buffer reaches steady capacity
        for _ in 0..40 {
            let _ = backend.feed_pcm(&s16_buf).unwrap();
        }
        let t0 = Instant::now();
        let (webos_feed_allocs, webos_feed_bytes) = measure_allocs(|| {
            for _ in 0..CHUNKS {
                let _ = backend.feed_pcm(&s16_buf).unwrap();
            }
        });
        let webos_feed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let webos_feed_mb_s =
            (TOTAL_BYTES as f64 / (1024.0 * 1024.0)) / (webos_feed_ms / 1000.0);

        // 7. WebOsAudioBackend::feed_processed_pcm (unity, steady state)
        let t0 = Instant::now();
        let (webos_proc_allocs, webos_proc_bytes) = measure_allocs(|| {
            for _ in 0..CHUNKS {
                let _ = backend.feed_processed_pcm(&s16_buf).unwrap();
            }
        });
        let webos_proc_ms = t0.elapsed().as_secs_f64() * 1000.0;

        println!(
            "BENCH_METRICS:\n\
             - PcmConverter(TPDF): {:.2} ms ({:.1} MB/s), allocs={} ({} B)\n\
             - SoftKneeLimiter(f64): {:.2} ms ({:.0} frames/ms), allocs={}\n\
             - SoftKneeLimiter(s16): {:.2} ms ({:.0} frames/ms), allocs={}\n\
             - VolumeRamp(s16 @0.5): {:.2} ms ({:.1} MB/s), allocs={}\n\
             - PcmRingBuffer(push+pop): {:.2} ms ({:.1} MB/s), allocs={}\n\
             - WebOsAudioBackend::feed_pcm(@0.5): {:.2} ms ({:.1} MB/s), allocs={} ({} B)\n\
             - WebOsAudioBackend::feed_processed_pcm: {:.2} ms, allocs={} ({} B)",
            conv_ms,
            conv_mb_s,
            conv_allocs,
            conv_bytes,
            lim_f64_ms,
            lim_f64_frames_ms,
            lim_f64_allocs,
            lim_s16_ms,
            lim_s16_frames_ms,
            lim_s16_allocs,
            vol_ms,
            vol_mb_s,
            vol_allocs,
            rb_ms,
            rb_mb_s,
            rb_allocs,
            webos_feed_ms,
            webos_feed_mb_s,
            webos_feed_allocs,
            webos_feed_bytes,
            webos_proc_ms,
            webos_proc_allocs,
            webos_proc_bytes,
        );

        // Strict zero-allocation contract across the entire hot audio path
        assert_eq!(conv_allocs, 0, "PcmConverter must not allocate");
        assert_eq!(lim_f64_allocs, 0, "SoftKneeLimiter::process_f64 must not allocate");
        assert_eq!(lim_s16_allocs, 0, "SoftKneeLimiter::process_s16le must not allocate");
        assert_eq!(vol_allocs, 0, "VolumeRamp::apply_s16le must not allocate");
        assert_eq!(scale_allocs, 0, "scale_pcm_s16le must not allocate");
        assert_eq!(rb_allocs, 0, "PcmRingBuffer push/pop must not allocate");
        assert_eq!(
            webos_feed_allocs, 0,
            "WebOsAudioBackend::feed_pcm must not allocate in steady state"
        );
        assert_eq!(
            webos_proc_allocs, 0,
            "WebOsAudioBackend::feed_processed_pcm must not allocate in steady state"
        );
    }
}
