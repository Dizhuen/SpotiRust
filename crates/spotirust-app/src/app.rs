//! SpotiRust application orchestrator:
//! - `--self-test`: deterministic end-to-end integration test across all 10 crates
//! - `--render-screens <dir>`: 1920x1080 PNG parity render of all 11 screens
//! - `--bench-budget`: RSS (< 40 MB) & frame CPU (< 16.6 ms) budget verification
//! - Normal TV mode: 60fps LG webOS 3.5 event loop with 4-thread image decoder pool
//!   and async network/lyrics/auth worker channel.

use spotirust_api::polling::PollingScheduler;
use spotirust_api::{SearchGeneration, SpotifyApi};
use spotirust_audio::{
    compute_replay_gain, AudioBackend, AudioEngine, AudioEvent, AudioQuality,
    HeadlessAudioBackend, WebOsAudioBackend, STALL_THRESHOLD_MS,
};
use spotirust_auth::{
    exchange_code, probe_client_id, ClientIdProbe, PairingGrantKind, PkceSession, TokenManager,
    TokenSet, TvPairingServer,
};
use spotirust_connect::jam::{JamInviteResponder, JamManager};
use spotirust_connect::zeroconf::{
    decrypt_inner_credential, encrypt_inner_credential, DhKeyPair, MdnsBroadcaster,
    SpotifyCredential, ZeroconfConfig, ConnectEvent, ZeroconfServer,
};
use spotirust_core::config::AppConfig;
use spotirust_core::i18n::Lang;
use spotirust_core::error::{Error, Result};
use spotirust_core::http::{HttpClient, HttpRequest, HttpResponse, HttpTransport};
use crate::native_player::{NativeCmd, NativeEvent, NativePlayerHandle};
use crate::paginator::{BackgroundPaginator, PaginationEvent};
use crate::tv_log;
use spotirust_core::jpeg::{decode_image_rgba, extract_artwork_palette, RgbaImage};
use spotirust_core::models::{
    AlbumSummary, ArtistPage, ArtistSummary, ConnectDevice, ContentKind, HomeFeed, ImageRef,
    Lyrics, PlaybackContext, PlaybackState, PlaylistSummary, RadioStation, RepeatMode,
    SearchResults, ShowSummary, Track, UserProfile,
};
use spotirust_lyrics::{active_line, parse_lrc, LyricsFetcher, LyricsQuery};
use spotirust_queue::{SkipOutcome, SmartQueue};
use spotirust_ui::font_atlas::{find_glyph, ATLAS_H, ATLAS_W, BAKED_SIZE};
use spotirust_ui::icon_atlas::{decode_icon_atlas, ICON_ATLAS_H, ICON_ATLAS_W, ICON_CELL};
use spotirust_ui::theme::BG_BASE;
use spotirust_ui::{
    build_ui_draw_list, build_ui_draw_list_into, render_all_demo_screens, ScreenId, UiAction,
    UiState,
};
use spotirust_webos::{
    DrawList, GlyphUv, IconUv, PlatformEvent, WebOsSurface, NATIVE_HEIGHT, NATIVE_WIDTH,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Bounded 2-thread image decoder pool (JPEG/progressive JPEG/PNG/WebP -> 256px RGBA).
/// Capped at 2 concurrent decoders to halve peak decode RAM spikes on webOS 3.5.
pub const MAX_IMAGE_DECODERS: usize = 2;
const MAX_PENDING_IMAGE_JOBS: usize = 128;
const MAX_DECODED_IMAGE_QUEUE: usize = 8;
const MAX_IMAGE_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_TEXTURE_UPLOADS_PER_FRAME: usize = 8;
const MAX_EVENTS_PER_BATCH: usize = 64;
const ART_CACHE_MAX_FILES: usize = 150;
const IMAGE_FAIL_RETRY_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_FAILED_IMAGE_CACHE: usize = 256;
const MDNS_POLL_INTERVAL_MS: u64 = 1_000;
const SEARCH_DEBOUNCE_MS: u64 = 280;
const IDLE_WAIT_MAX_MS: u64 = 5_000;
const BACKGROUND_WAIT_MAX_MS: u64 = 30_000;
const RSS_BUDGET_KB: u64 = 40 * 1024;
const FRAME_BUDGET_MS: f64 = 16.6;

#[derive(Debug, Clone)]
pub struct BenchReport {
    pub peak_rss_kb: u64,
    pub current_rss_kb: u64,
    pub avg_frame_ms: f64,
    pub frames_measured: usize,
}

struct SharedHttp(Arc<HttpClient>);

impl HttpTransport for SharedHttp {
    fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
        self.0.execute(req)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[allow(dead_code)]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn detect_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if !ip.is_unspecified() && !ip.is_loopback() {
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

fn parse_audio_quality(s: &str) -> AudioQuality {
    match s.trim().to_ascii_lowercase().as_str() {
        "low" | "96" | "low96" => AudioQuality::Low96,
        "normal" | "160" | "normal160" => AudioQuality::Normal160,
        _ => AudioQuality::High320,
    }
}

fn glyph_lookup(ch: char, bold: bool, size: f32) -> Option<GlyphUv> {
    let g = find_glyph(ch, bold)?;
    let scale = size / BAKED_SIZE;
    let inv_w = 1.0 / (ATLAS_W as f32);
    let inv_h = 1.0 / (ATLAS_H as f32);
    Some(GlyphUv {
        u0: (g.x as f32) * inv_w,
        v0: (g.y as f32) * inv_h,
        u1: ((g.x + g.w) as f32) * inv_w,
        v1: ((g.y + g.h) as f32) * inv_h,
        xoff: (g.xoff as f32) * scale,
        yoff: (g.yoff as f32) * scale,
        w: (g.w as f32) * scale,
        h: (g.h as f32) * scale,
        advance: ((g.adv_16 as f32) / 16.0) * scale,
    })
}

fn icon_lookup(idx: usize) -> Option<IconUv> {
    let cols = (ICON_ATLAS_W / ICON_CELL) as usize;
    let rows = (ICON_ATLAS_H / ICON_CELL) as usize;
    if idx >= cols * rows {
        return None;
    }
    let col = idx % cols;
    let row = idx / cols;
    let inv_w = 1.0 / (ICON_ATLAS_W as f32);
    let inv_h = 1.0 / (ICON_ATLAS_H as f32);
    let x = (col as u32 * ICON_CELL) as f32;
    let y = (row as u32 * ICON_CELL) as f32;
    let s = ICON_CELL as f32;
    Some(IconUv {
        u0: x * inv_w,
        v0: y * inv_h,
        u1: (x + s) * inv_w,
        v1: (y + s) * inv_h,
        aspect: 1.0,
        full_color: false,
    })
}

fn build_icon_atlas_rgba() -> Vec<u8> {
    let alpha = decode_icon_atlas();
    let mut rgba = Vec::with_capacity(alpha.len() * 4);
    for a in alpha {
        rgba.push(255);
        rgba.push(255);
        rgba.push(255);
        rgba.push(a);
    }
    rgba
}

/// Extracts a rich, readable dominant accent RGB color from decoded album artwork
/// for the Now Playing / Lyrics ambient backdrop.
#[allow(dead_code)]
fn extract_dominant_accent(img: &RgbaImage) -> [u8; 3] {
    if img.width == 0 || img.height == 0 || img.data.len() < 4 {
        return [36, 136, 108];
    }
    let step_x = (img.width / 8).max(1);
    let step_y = (img.height / 8).max(1);
    let mut best_rgb = [36u8, 136, 108];
    let mut best_score: f32 = -1.0;
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;
    let mut count: u64 = 0;

    let mut y = step_y / 2;
    while y < img.height {
        let mut x = step_x / 2;
        while x < img.width {
            let idx = ((y * img.width + x) as usize) * 4;
            if idx + 3 < img.data.len() {
                let r = img.data[idx] as f32;
                let g = img.data[idx + 1] as f32;
                let b = img.data[idx + 2] as f32;
                let max_c = r.max(g).max(b);
                let min_c = r.min(g).min(b);
                let sat = if max_c > 1.0 { (max_c - min_c) / max_c } else { 0.0 };
                let lum: f32 = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                sum_r += r as u64;
                sum_g += g as u64;
                sum_b += b as u64;
                count += 1;
                // Prefer colorful mid-tone pixels over near-black or blown-out white
                if lum > 32.0 && lum < 225.0 {
                    let mid_bonus = 1.0 - ((lum - 128.0).abs() / 128.0);
                    let score = sat * 2.2 + mid_bonus * 0.6;
                    if score > best_score {
                        best_score = score;
                        best_rgb = [r as u8, g as u8, b as u8];
                    }
                }
            }
            x += step_x;
        }
        y += step_y;
    }
    if best_score < 0.35 && count > 0 {
        let r = ((sum_r / count) as u8).clamp(36, 180);
        let g = ((sum_g / count) as u8).clamp(36, 180);
        let b = ((sum_b / count) as u8).clamp(44, 190);
        return [r, g, b];
    }
    best_rgb
}

// ============================================================================
// Bounded 4-Thread Image Decoder Pool
// ============================================================================

struct ImageJob {
    texture_id: u64,
    url: String,
}

struct ImageQueueState {
    jobs: VecDeque<ImageJob>,
    in_flight: HashSet<u64>,
    failed: HashMap<u64, Instant>,
    closed: bool,
}

struct InFlightGuard<'a> {
    pair: &'a (Mutex<ImageQueueState>, Condvar),
    pending_count: &'a AtomicUsize,
    texture_id: u64,
    delivered: bool,
    mark_failed: bool,
}

impl<'a> Drop for InFlightGuard<'a> {
    fn drop(&mut self) {
        let (lock, _) = self.pair;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.in_flight.remove(&self.texture_id);
        if self.mark_failed {
            if guard.failed.len() >= MAX_FAILED_IMAGE_CACHE {
                let now = Instant::now();
                guard
                    .failed
                    .retain(|_, ts| now.saturating_duration_since(*ts) < IMAGE_FAIL_RETRY_COOLDOWN);
                if guard.failed.len() >= MAX_FAILED_IMAGE_CACHE {
                    guard.failed.clear();
                }
            }
            guard.failed.insert(self.texture_id, Instant::now());
        }
        if !self.delivered {
            self.pending_count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

struct ReadyQueue {
    items: VecDeque<(u64, RgbaImage)>,
    closed: bool,
}

fn push_ready_blocking(ready_pair: &(Mutex<ReadyQueue>, Condvar), item: (u64, RgbaImage)) -> bool {
    let (lock, cv) = ready_pair;
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    while guard.items.len() >= MAX_DECODED_IMAGE_QUEUE && !guard.closed {
        guard = match cv.wait(guard) {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
    }
    if !guard.closed {
        guard.items.push_back(item);
        drop(guard);
        spotirust_webos::wake_event_loop();
        true
    } else {
        false
    }
}

pub struct ImageDecoderPool {
    shared: Arc<(Mutex<ImageQueueState>, Condvar)>,
    ready: Arc<(Mutex<ReadyQueue>, Condvar)>,
    pending_count: Arc<AtomicUsize>,
    workers: Vec<JoinHandle<()>>,
}

fn art_cache_file_path(cache_dir: &Path, texture_id: u64) -> PathBuf {
    cache_dir.join(format!("{:016x}.img", texture_id))
}

fn prune_art_cache(cache_dir: &Path, max_files: usize) {
    let entries = match std::fs::read_dir(cache_dir) {
        Ok(rd) => rd,
        Err(_) => return,
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("img") {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        files.push((mtime, path));
    }
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(mtime, _)| *mtime);
    let remove_count = files.len() - max_files;
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

impl ImageDecoderPool {
    #[cfg(test)]
    pub fn start(http: Option<Arc<HttpClient>>) -> Self {
        Self::start_with_cache(http, None)
    }

    pub fn start_with_cache(http: Option<Arc<HttpClient>>, cache_dir: Option<PathBuf>) -> Self {
        if let Some(ref dir) = cache_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let shared = Arc::new((
            Mutex::new(ImageQueueState {
                jobs: VecDeque::with_capacity(MAX_PENDING_IMAGE_JOBS),
                in_flight: HashSet::new(),
                failed: HashMap::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let ready = Arc::new((
            Mutex::new(ReadyQueue {
                items: VecDeque::with_capacity(MAX_DECODED_IMAGE_QUEUE),
                closed: false,
            }),
            Condvar::new(),
        ));
        let pending_count = Arc::new(AtomicUsize::new(0));
        let shared_disk_writes = Arc::new(AtomicU32::new(0));
        let cache_pruning = Arc::new(AtomicBool::new(false));
        let decode_gate = Arc::new(Mutex::new(()));
        let mut workers = Vec::with_capacity(MAX_IMAGE_DECODERS);

        for idx in 0..MAX_IMAGE_DECODERS {
            let pair = Arc::clone(&shared);
            let ready_clone = Arc::clone(&ready);
            let pending_clone = Arc::clone(&pending_count);
            let writes_clone = Arc::clone(&shared_disk_writes);
            let pruning_clone = Arc::clone(&cache_pruning);
            let decode_gate_clone = Arc::clone(&decode_gate);
            let http_clone = http.clone();
            let worker_cache = cache_dir.clone();
            let builder = thread::Builder::new().name(format!("img-dec-{}", idx));
            if let Ok(handle) = builder.spawn(move || {
                // Dedicated per-worker HttpClient keeps its own persistent CURL* handle warm
                // on i.scdn.co (HTTP/1.1 keep-alive / HTTP/2) without contending with API calls.
                let worker_http: Option<Arc<HttpClient>> = if http_clone.is_some() {
                    HttpClient::new().ok().map(Arc::new).or(http_clone)
                } else {
                    None
                };

                loop {
                    let job = {
                        let (lock, cv) = &*pair;
                        let mut guard = match lock.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        while guard.jobs.is_empty() && !guard.closed {
                            guard = match cv.wait(guard) {
                                Ok(g) => g,
                                Err(p) => p.into_inner(),
                            };
                        }
                        if guard.closed && guard.jobs.is_empty() {
                            return;
                        }
                        // LIFO: prioritize the most recently requested (currently visible) covers.
                        guard.jobs.pop_back()
                    };

                    if let Some(job) = job {
                        // RAII guard ensures `in_flight` and `pending_count` are always cleared
                        // even on HTTP/JPEG errors, and records failed URLs for cooldown backoff.
                        let mut guard = InFlightGuard {
                            pair: &pair,
                            pending_count: &pending_clone,
                            texture_id: job.texture_id,
                            delivered: false,
                            mark_failed: false,
                        };

                        // 1. Fast path: on-disk artwork cache (< 1 ms, zero network I/O).
                        if let Some(ref dir) = worker_cache {
                            let cache_path = art_cache_file_path(dir, job.texture_id);
                            if let Ok(cached_bytes) = std::fs::read(&cache_path) {
                                let decoded = {
                                    let _decode_lock = match decode_gate_clone.lock() {
                                        Ok(g) => g,
                                        Err(p) => p.into_inner(),
                                    };
                                    decode_image_rgba(&cached_bytes, 192, 192)
                                };
                                if let Some(img) = decoded {
                                    guard.delivered =
                                        push_ready_blocking(&ready_clone, (job.texture_id, img));
                                    continue;
                                }
                                let _ = std::fs::remove_file(&cache_path);
                            }
                        }

                        // 2. Network fetch over persistent per-worker keep-alive handle.
                        if let Some(ref client) = worker_http {
                            match client.execute(&HttpRequest::get(&job.url).with_max_response_bytes(MAX_IMAGE_RESPONSE_BYTES)) {
                                Ok(resp) if resp.status >= 200 && resp.status < 300 => {
                                    let decoded = {
                                        let _decode_lock = match decode_gate_clone.lock() {
                                            Ok(g) => g,
                                            Err(p) => p.into_inner(),
                                        };
                                        decode_image_rgba(&resp.body, 192, 192)
                                    };
                                    if let Some(img) = decoded {
                                        if let Some(ref dir) = worker_cache {
                                            let cache_path =
                                                art_cache_file_path(dir, job.texture_id);
                                            if std::fs::write(&cache_path, &resp.body).is_ok() {
                                                let n = writes_clone
                                                    .fetch_add(1, Ordering::Relaxed)
                                                    .wrapping_add(1);
                                                if n % 16 == 0
                                                    && pruning_clone
                                                        .compare_exchange(
                                                            false,
                                                            true,
                                                            Ordering::AcqRel,
                                                            Ordering::Relaxed,
                                                        )
                                                        .is_ok()
                                                {
                                                    prune_art_cache(dir, ART_CACHE_MAX_FILES);
                                                    pruning_clone.store(false, Ordering::Release);
                                                }
                                            }
                                        }
                                        guard.delivered = push_ready_blocking(
                                            &ready_clone,
                                            (job.texture_id, img),
                                        );
                                    } else {
                                        guard.mark_failed = true;
                                        tv_log::log_line(
                                            "ARTWORK",
                                            &format!(
                                                "Decode failed url={} bytes={}",
                                                job.url,
                                                resp.body.len()
                                            ),
                                        );
                                    }
                                }
                                Ok(resp) => {
                                    guard.mark_failed = true;
                                    tv_log::log_line(
                                        "ARTWORK",
                                        &format!("HTTP {} url={}", resp.status, job.url),
                                    );
                                }
                                Err(err) => {
                                    guard.mark_failed = true;
                                    tv_log::log_line(
                                        "ARTWORK",
                                        &format!("Fetch failed url={}: {}", job.url, err),
                                    );
                                }
                            }
                        }
                    }
                }
            }) {
                workers.push(handle);
            }
        }

        Self {
            shared,
            ready,
            pending_count,
            workers,
        }
    }

    #[cfg(test)]
    pub fn thread_count(&self) -> usize {
        self.workers.len()
    }

    #[cfg(test)]
    pub fn in_flight_count(&self) -> usize {
        let (lock, _) = &*self.shared;
        match lock.lock() {
            Ok(g) => g.in_flight.len(),
            Err(p) => p.into_inner().in_flight.len(),
        }
    }

    pub fn enqueue(&self, texture_id: u64, url: String) -> bool {
        if url.is_empty() {
            return false;
        }
        let (lock, cv) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.closed || guard.in_flight.contains(&texture_id) {
            return false;
        }
        if let Some(&failed_at) = guard.failed.get(&texture_id) {
            if failed_at.elapsed() < IMAGE_FAIL_RETRY_COOLDOWN {
                return false;
            }
            guard.failed.remove(&texture_id);
        }
        if guard.jobs.len() >= MAX_PENDING_IMAGE_JOBS {
            if let Some(evicted) = guard.jobs.pop_front() {
                guard.in_flight.remove(&evicted.texture_id);
                self.pending_count.fetch_sub(1, Ordering::AcqRel);
            }
        }
        guard.in_flight.insert(texture_id);
        guard.jobs.push_back(ImageJob { texture_id, url });
        self.pending_count.fetch_add(1, Ordering::AcqRel);
        cv.notify_one();
        true
    }

    pub fn try_recv_decoded(&self) -> Option<(u64, RgbaImage)> {
        let (lock, cv) = &*self.ready;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let item = guard.items.pop_front();
        if item.is_some() {
            self.pending_count.fetch_sub(1, Ordering::AcqRel);
            cv.notify_one();
        }
        item
    }

    /// Lock-free O(1) check used every frame on the UI thread (zero mutex acquisitions).
    #[inline]
    pub fn has_pending_work(&self) -> bool {
        self.pending_count.load(Ordering::Acquire) > 0
    }

    pub fn shutdown(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.closed = true;
            guard.jobs.clear();
            cv.notify_all();
        }
        {
            let (lock, cv) = &*self.ready;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.closed = true;
            guard.items.clear();
            cv.notify_all();
        }
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        self.pending_count.store(0, Ordering::Release);
    }
}

impl Drop for ImageDecoderPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn enqueue_artwork_url(surface: &WebOsSurface, pool: &ImageDecoderPool, url: &str) {
    if url.is_empty() {
        return;
    }
    let tid = spotirust_ui::render::artwork_texture_id(url);
    if !surface.has_texture(tid) {
        pool.enqueue(tid, url.to_string());
    }
}

const MAX_ARTWORK_URL_REGISTRY: usize = 2048;

fn register_and_enqueue_art(
    surface: &WebOsSurface,
    pool: &ImageDecoderPool,
    artwork_urls: &mut HashMap<u64, String>,
    url: &str,
) {
    if url.is_empty() {
        return;
    }
    let tid = spotirust_ui::render::artwork_texture_id(url);
    if !artwork_urls.contains_key(&tid) {
        if artwork_urls.len() >= MAX_ARTWORK_URL_REGISTRY {
            artwork_urls.clear();
        }
        artwork_urls.insert(tid, url.to_string());
    }
    enqueue_artwork_url(surface, pool, url);
}

// ============================================================================
// Async Network / API / Lyrics / Auth Worker Channel
// ============================================================================

enum WorkerCmd {
    FetchHomeAndProfile,
    FetchDevices,
    FetchLibrary,
    FetchQueue,
    FetchCollectionTracks {
        uri: String,
        req_gen: u64,
    },
    FetchRadio {
        seed_uri: String,
        fallback_track: Option<Track>,
    },
    Search {
        query: String,
        ticket: u64,
    },
    FetchLyrics(LyricsQuery),
    PollPlayback,
    CheckTrackLiked(String),
    FetchArtistPage(String),
    SetFollowArtist {
        artist_id: String,
        follow: bool,
    },
    AddTrackToPlaylist {
        playlist_id: String,
        playlist_name: String,
        track_uri: String,
    },
    RemoveTrackFromPlaylist {
        playlist_id: String,
        track_uri: String,
    },
    ToggleLike {
        track_id: String,
        liked: bool,
        track: Option<Track>,
    },
    PlayUri(String),
    PlayUris(Vec<String>),
    #[allow(dead_code)]
    PlayCollectionShuffled(String),
    QueueUri(String),
    TransferDevice(String),
    Pause,
    Resume,
    NextTrack,
    PrevTrack,
    SeekMs(u32),
    SetVolume(u8),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    ExchangePairing {
        client_id: String,
        code: String,
        redirect_uri: String,
        code_verifier: String,
    },
    ExchangePlaybackCode {
        client_id: String,
        code: String,
        code_verifier: String,
        redirect_uri: String,
    },
    SaveConfig {
        path: PathBuf,
        config: Box<AppConfig>,
    },
    SaveCachedBlob {
        config_dir: PathBuf,
        username: String,
        blob: Vec<u8>,
    },
    SaveCachedLikedTracks(Vec<Track>),
    DeleteFiles(Vec<PathBuf>),
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ApiFailure {
    Unauthorized(String),
    RateLimited { retry_after_secs: u64 },
    QuotaExhausted,
    Network(String),
    NoActiveDevice,
    Other(String),
}

fn classify_api_error(err: &Error) -> ApiFailure {
    match err {
        Error::SignInExpired | Error::Auth(_) | Error::HttpStatus { status: 401, .. } => {
            ApiFailure::Unauthorized(err.to_string())
        }
        Error::RateLimited { retry_after_secs } => ApiFailure::RateLimited {
            retry_after_secs: (*retry_after_secs).max(1),
        },
        Error::QuotaExhausted => ApiFailure::QuotaExhausted,
        Error::Network(msg) => ApiFailure::Network(msg.clone()),
        Error::HttpStatus { status: 404, body }
            if body.is_empty()
                || body.contains("NO_ACTIVE_DEVICE")
                || body.contains("Device not found") =>
        {
            ApiFailure::NoActiveDevice
        }
        _ => ApiFailure::Other(err.to_string()),
    }
}

#[inline]
fn send_worker_event(ev_tx: &mpsc::Sender<WorkerEvent>, ev: WorkerEvent) {
    if ev_tx.send(ev).is_ok() {
        spotirust_webos::wake_event_loop();
    }
}

fn report_api_err(ev_tx: &mpsc::Sender<WorkerEvent>, err: Error) {
    let failure = classify_api_error(&err);
    tv_log::log_line("API", &format!("Error: {:?}", failure));
    send_worker_event(&ev_tx, WorkerEvent::ApiError(failure));
}

fn is_no_active_device(err: &Error) -> bool {
    matches!(classify_api_error(err), ApiFailure::NoActiveDevice)
}

fn pick_best_device_id(devs: &[ConnectDevice]) -> Option<String> {
    devs.iter()
        .find(|d| d.is_active && !d.is_restricted && !d.id.is_empty())
        .or_else(|| devs.iter().find(|d| !d.is_restricted && !d.id.is_empty()))
        .map(|d| d.id.clone())
}

fn run_with_device_fallback<F>(
    api: &SpotifyApi<SharedHttp>,
    active_device_id: &mut Option<String>,
    ev_tx: &mpsc::Sender<WorkerEvent>,
    mut op: F,
) where
    F: FnMut(&SpotifyApi<SharedHttp>, Option<&str>) -> Result<()>,
{
    match op(api, active_device_id.as_deref()) {
        Ok(()) => {}
        Err(e) if is_no_active_device(&e) => match api.get_devices() {
            Ok(devs) => {
                let picked = pick_best_device_id(&devs);
                send_worker_event(&ev_tx, WorkerEvent::DevicesLoaded(devs));
                if let Some(dev_id) = picked {
                    *active_device_id = Some(dev_id);
                    if let Err(e2) = op(api, active_device_id.as_deref()) {
                        report_api_err(ev_tx, e2);
                    }
                } else {
                    report_api_err(ev_tx, e);
                }
            }
            Err(_) => report_api_err(ev_tx, e),
        },
        Err(e) => report_api_err(ev_tx, e),
    }
}

enum WorkerEvent {
    ProfileLoaded(UserProfile),
    HomeLoaded(HomeFeed),
    DevicesLoaded(Vec<ConnectDevice>),
    LibraryLoaded {
        liked: Vec<Track>,
        playlists: Vec<PlaylistSummary>,
        albums: Vec<AlbumSummary>,
        artists: Vec<ArtistSummary>,
        shows: Vec<ShowSummary>,
        is_cached: bool,
    },
    QueueLoaded { current: Option<Track>, next_up: Vec<Track> },
    CollectionTracksLoaded {
        uri: String,
        req_gen: u64,
        tracks: Vec<Track>,
        total: usize,
        append: bool,
        has_more: bool,
    },
    CollectionPaginationEnded {
        uri: String,
        req_gen: u64,
    },
    RadioLoaded(RadioStation),
    SearchLoaded {
        ticket: u64,
        results: SearchResults,
    },
    LyricsLoaded {
        track_id: String,
        lyrics: Option<Lyrics>,
    },
    TrackLikedChecked {
        track_id: String,
        liked: bool,
    },
    ArtistPageLoaded(ArtistPage),
    ArtistFollowToggled {
        artist_id: String,
        following: bool,
        ok: bool,
    },
    PlaylistTrackMutated {
        playlist_name: String,
        added: bool,
        ok: bool,
    },
    LikeToggled {
        track_id: String,
        liked: bool,
        track: Option<Track>,
        ok: bool,
    },
    PlaybackPolled(Option<PlaybackState>),
    AuthTokensUpdated(TokenSet),
    PlaybackTokenReady(String),
    AuthError(String),
    ApiError(ApiFailure),
}

struct AppWorker {
    tx: mpsc::Sender<WorkerCmd>,
    rx: mpsc::Receiver<WorkerEvent>,
    collection_gen: Arc<AtomicU64>,
    paginator: Arc<BackgroundPaginator<SharedHttp>>,
    handle: Option<JoinHandle<()>>,
}

impl AppWorker {
    fn start(
        http: Option<Arc<HttpClient>>,
        tokens: Arc<TokenManager>,
        cache_dir: PathBuf,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<WorkerEvent>();
        let collection_gen = Arc::new(AtomicU64::new(0));
        let worker_collection_gen = Arc::clone(&collection_gen);

        let paginator_ev_tx = ev_tx.clone();
        let paginator_gen = Arc::clone(&collection_gen);
        let paginator = Arc::new(BackgroundPaginator::<SharedHttp>::spawn(move |ev| match ev {
            PaginationEvent::Page {
                uri,
                req_gen,
                tracks,
                total,
                offset: _,
                append,
                has_more,
            } => {
                if paginator_gen.load(Ordering::Acquire) != req_gen {
                    return;
                }
                send_worker_event(
                    &paginator_ev_tx,
                    WorkerEvent::CollectionTracksLoaded {
                        uri,
                        req_gen,
                        tracks,
                        total,
                        append,
                        has_more,
                    },
                );
            }
            PaginationEvent::Error {
                uri,
                req_gen,
                first_page,
                error,
            } => {
                if paginator_gen.load(Ordering::Acquire) != req_gen {
                    return;
                }
                if first_page {
                    send_worker_event(
                        &paginator_ev_tx,
                        WorkerEvent::CollectionTracksLoaded {
                            uri,
                            req_gen,
                            tracks: Vec::new(),
                            total: 0,
                            append: false,
                            has_more: false,
                        },
                    );
                } else {
                    send_worker_event(
                        &paginator_ev_tx,
                        WorkerEvent::CollectionPaginationEnded { uri, req_gen },
                    );
                }
                report_api_err(&paginator_ev_tx, error);
            }
        }));
        let worker_paginator = Arc::clone(&paginator);

        let handle = thread::Builder::new()
            .name("spotirust-net".into())
            .spawn(move || {
                let account_cache_dir = cache_dir.join("account");
                let api = http.as_ref().map(|c| {
                    Arc::new(
                        SpotifyApi::new(SharedHttp(Arc::clone(c)), Arc::clone(&tokens))
                            .with_cache_dir(account_cache_dir.clone()),
                    )
                });
                let lyrics_fetcher = http
                    .as_ref()
                    .map(|c| LyricsFetcher::new(SharedHttp(Arc::clone(c)), cache_dir.join("lyrics")));
                let worker_search_gen = SearchGeneration::new();
                let mut active_device_id: Option<String> = None;
                let mut last_account_id: Option<String> =
                    std::fs::read_to_string(account_cache_dir.join("last_account.txt"))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());

                while let Ok(cmd) = cmd_rx.recv() {
                    if matches!(cmd, WorkerCmd::Shutdown) {
                        break;
                    }
                    match cmd {
                        WorkerCmd::Shutdown => break,
                        WorkerCmd::SaveConfig { path, config } => {
                            let _ = config.save(&path);
                        }
                        WorkerCmd::DeleteFiles(paths) => {
                            worker_paginator.cancel();
                            for path in paths {
                                let _ = std::fs::remove_file(path);
                            }
                            spotirust_api::account_cache::clear_account_cache(&account_cache_dir);
                            let _ = std::fs::remove_file(account_cache_dir.join("last_account.txt"));
                            last_account_id = None;
                        }
                        WorkerCmd::SaveCachedBlob {
                            config_dir,
                            username,
                            blob,
                        } => {
                            if let Err(err) = crate::native_player::save_cached_blob(
                                &config_dir,
                                &username,
                                &blob,
                            ) {
                                tv_log::log_line(
                                    "CONNECT",
                                    &format!("Failed to persist Zeroconf blob: {}", err),
                                );
                            }
                        }
                        WorkerCmd::SaveCachedLikedTracks(tracks) => {
                            if let Some(ref aid) = last_account_id {
                                let _ = spotirust_api::account_cache::save_liked_tracks(
                                    &account_cache_dir,
                                    aid,
                                    &tracks,
                                );
                            }
                        }
                        WorkerCmd::FetchHomeAndProfile => {
                            if let Some(ref api) = api {
                                // 1. Instant cold-start hydration from verified account-scoped disk cache (<5 ms).
                                let mut hydrated_me = false;
                                let mut hydrated_home = false;
                                if let Some(ref aid) = last_account_id {
                                    if let Some(cached_me) = api.load_cached_profile(aid) {
                                        hydrated_me = true;
                                        send_worker_event(
                                            &ev_tx,
                                            WorkerEvent::ProfileLoaded(cached_me),
                                        );
                                    }
                                    if let Some(cached_home) = api.load_cached_home_feed(aid) {
                                        hydrated_home = true;
                                        send_worker_event(
                                            &ev_tx,
                                            WorkerEvent::HomeLoaded(cached_home),
                                        );
                                    }
                                }
                                // Spotifast-aligned 15-min cache freshness: skip Web API calls when cache is fresh.
                                let fresh_secs = spotirust_api::account_cache::ACCOUNT_CACHE_FRESH_SECS;
                                if hydrated_me
                                    && hydrated_home
                                    && api.is_profile_cache_fresh(fresh_secs)
                                    && api.is_home_cache_fresh(fresh_secs)
                                {
                                    tv_log::log_line(
                                        "API",
                                        "Hydrated fresh profile & home from cache (0 Web API calls)",
                                    );
                                    continue;
                                }
                                // 2. Refresh profile & home feed from Spotify and atomically update disk cache.
                                tv_log::log_line("API", "Fetching user profile & home feed");
                                let mut abort_home = false;
                                match api.get_me() {
                                    Ok(me) => {
                                        if !me.id.is_empty() {
                                            if last_account_id.as_deref() != Some(me.id.as_str()) {
                                                let _ = std::fs::create_dir_all(&account_cache_dir);
                                                let _ = std::fs::write(
                                                    account_cache_dir.join("last_account.txt"),
                                                    &me.id,
                                                );
                                                last_account_id = Some(me.id.clone());
                                            }
                                            api.save_cached_profile(&me.id, &me);
                                        }
                                        tv_log::log_line(
                                            "API",
                                            &format!("ProfileLoaded user={}", me.display_name),
                                        );
                                        send_worker_event(&ev_tx, WorkerEvent::ProfileLoaded(me));
                                    }
                                    Err(e) => {
                                        abort_home = matches!(
                                            e,
                                            Error::QuotaExhausted
                                                | Error::RateLimited { .. }
                                                | Error::SignInExpired
                                        );
                                        report_api_err(&ev_tx, e);
                                    }
                                }
                                if abort_home {
                                    continue;
                                }
                                match api.fetch_home_feed() {
                                    Ok(home) => {
                                        tv_log::log_line(
                                            "API",
                                            &format!(
                                                "HomeLoaded shortcuts={} shelves={}",
                                                home.shortcuts.len(),
                                                home.shelves.len()
                                            ),
                                        );
                                        send_worker_event(&ev_tx, WorkerEvent::HomeLoaded(home));
                                    }
                                    Err(e) => report_api_err(&ev_tx, e),
                                }
                            }
                        }
                        WorkerCmd::FetchDevices => {
                            if let Some(ref api) = api {
                                match api.get_devices() {
                                    Ok(devs) => {
                                        if let Some(picked) = pick_best_device_id(&devs) {
                                            active_device_id = Some(picked);
                                        }
                                        send_worker_event(&ev_tx, WorkerEvent::DevicesLoaded(devs));
                                    }
                                    Err(e) => report_api_err(&ev_tx, e),
                                }
                            }
                        }
                        WorkerCmd::FetchLibrary => {
                            if let Some(ref api) = api {
                                // 1. Instant hydration from disk cache if available for the active account.
                                let mut hydrated_library = false;
                                if let Some(ref aid) = last_account_id {
                                    let c_liked = api.load_cached_liked_tracks(aid);
                                    let c_playlists = api.load_cached_playlists(aid);
                                    let c_albums = api.load_cached_albums(aid);
                                    let c_artists = api.load_cached_artists(aid);
                                    let c_shows = api.load_cached_shows(aid);
                                    if c_liked.is_some()
                                        || c_playlists.is_some()
                                        || c_albums.is_some()
                                        || c_artists.is_some()
                                        || c_shows.is_some()
                                    {
                                        hydrated_library = true;
                                        send_worker_event(
                                            &ev_tx,
                                            WorkerEvent::LibraryLoaded {
                                                liked: c_liked.unwrap_or_default(),
                                                playlists: c_playlists.unwrap_or_default(),
                                                albums: c_albums.unwrap_or_default(),
                                                artists: c_artists.unwrap_or_default(),
                                                shows: c_shows.unwrap_or_default(),
                                                is_cached: true,
                                            },
                                        );
                                    }
                                }
                                // Spotifast-aligned 15-min freshness TTL: avoid 5 Web API calls when cache is fresh.
                                let fresh_secs = spotirust_api::account_cache::ACCOUNT_CACHE_FRESH_SECS;
                                if hydrated_library && api.is_library_cache_fresh(fresh_secs) {
                                    tv_log::log_line(
                                        "API",
                                        "Hydrated fresh library from cache (0 Web API calls)",
                                    );
                                    continue;
                                }
                                // 2. Fetch fresh library pages; abort immediately on QuotaExhausted/429
                                // without firing remaining requests or wiping cached UI lists.
                                let liked = match api.fetch_liked_songs(50, 0) {
                                    Ok(p) => p.items,
                                    Err(e) => {
                                        let fatal = matches!(
                                            e,
                                            Error::QuotaExhausted
                                                | Error::RateLimited { .. }
                                                | Error::SignInExpired
                                        );
                                        report_api_err(&ev_tx, e);
                                        if fatal {
                                            continue;
                                        }
                                        Vec::new()
                                    }
                                };
                                let playlists = match api.fetch_playlists(50, 0) {
                                    Ok(p) => p.items,
                                    Err(e)
                                        if matches!(
                                            e,
                                            Error::QuotaExhausted
                                                | Error::RateLimited { .. }
                                                | Error::SignInExpired
                                        ) =>
                                    {
                                        report_api_err(&ev_tx, e);
                                        continue;
                                    }
                                    Err(_) => Vec::new(),
                                };
                                let albums = match api.fetch_saved_albums(50, 0) {
                                    Ok(p) => p.items,
                                    Err(e)
                                        if matches!(
                                            e,
                                            Error::QuotaExhausted
                                                | Error::RateLimited { .. }
                                                | Error::SignInExpired
                                        ) =>
                                    {
                                        report_api_err(&ev_tx, e);
                                        continue;
                                    }
                                    Err(_) => Vec::new(),
                                };
                                let artists = match api.fetch_followed_artists(50) {
                                    Ok(v) => v,
                                    Err(e)
                                        if matches!(
                                            e,
                                            Error::QuotaExhausted
                                                | Error::RateLimited { .. }
                                                | Error::SignInExpired
                                        ) =>
                                    {
                                        report_api_err(&ev_tx, e);
                                        continue;
                                    }
                                    Err(_) => Vec::new(),
                                };
                                let shows = match api.fetch_saved_shows(50, 0) {
                                    Ok(p) => p.items,
                                    Err(e)
                                        if matches!(
                                            e,
                                            Error::QuotaExhausted
                                                | Error::RateLimited { .. }
                                                | Error::SignInExpired
                                        ) =>
                                    {
                                        report_api_err(&ev_tx, e);
                                        continue;
                                    }
                                    Err(_) => Vec::new(),
                                };
                                if let Some(ref aid) = last_account_id {
                                    if !liked.is_empty() {
                                        api.save_cached_liked_tracks(aid, &liked);
                                    }
                                    if !playlists.is_empty() {
                                        api.save_cached_playlists(aid, &playlists);
                                    }
                                    if !albums.is_empty() {
                                        api.save_cached_albums(aid, &albums);
                                    }
                                    if !artists.is_empty() {
                                        api.save_cached_artists(aid, &artists);
                                    }
                                    if !shows.is_empty() {
                                        api.save_cached_shows(aid, &shows);
                                    }
                                }
                                send_worker_event(&ev_tx, WorkerEvent::LibraryLoaded {
                                    liked,
                                    playlists,
                                    albums,
                                    artists,
                                    shows,
                                    is_cached: false,
                                });
                            }
                        }
                        WorkerCmd::FetchQueue => {
                            if let Some(ref api) = api {
                                match api.get_queue() {
                                    Ok(q) => {
                                        send_worker_event(&ev_tx, WorkerEvent::QueueLoaded {
                                            current: q.currently_playing,
                                            next_up: q.queue,
                                        });
                                    }
                                    Err(e) => report_api_err(&ev_tx, e),
                                }
                            }
                        }
                        WorkerCmd::FetchCollectionTracks { uri, req_gen } => {
                            if let Some(ref api) = api {
                                if worker_collection_gen.load(Ordering::Acquire) != req_gen {
                                    continue;
                                }
                                let fresh_secs = spotirust_api::account_cache::ACCOUNT_CACHE_FRESH_SECS;
                                if uri == "spotify:collection:tracks" && api.is_liked_cache_fresh(fresh_secs) {
                                    if let Some(ref aid) = last_account_id {
                                        if let Some(cached) = api.load_cached_liked_tracks(aid) {
                                            if !cached.is_empty() {
                                                let total = cached.len();
                                                tv_log::log_line(
                                                    "API",
                                                    &format!(
                                                        "Hydrated fresh Liked Songs from cache ({} tracks, 0 Web API calls)",
                                                        total
                                                    ),
                                                );
                                                send_worker_event(
                                                    &ev_tx,
                                                    WorkerEvent::CollectionTracksLoaded {
                                                        uri,
                                                        req_gen,
                                                        tracks: cached,
                                                        total,
                                                        append: false,
                                                        has_more: false,
                                                    },
                                                );
                                                continue;
                                            }
                                        }
                                    }
                                }
                                tv_log::log_line(
                                    "API",
                                    &format!("FetchCollectionTracks (non-blocking) uri={}", uri),
                                );
                                worker_paginator.start(Arc::clone(api), uri, req_gen);
                            }
                        }
                        WorkerCmd::FetchRadio {
                            seed_uri,
                            fallback_track,
                        } => {
                            if let Some(ref api) = api {
                                let seed = fallback_track
                                    .filter(|t| seed_uri.is_empty() || t.uri == seed_uri)
                                    .unwrap_or_else(|| Track {
                                        id: seed_uri
                                            .rsplit(':')
                                            .next()
                                            .unwrap_or(&seed_uri)
                                            .to_string(),
                                        uri: seed_uri.clone(),
                                        ..Track::default()
                                    });
                                if !seed.id.is_empty() {
                                    match api.fetch_track_radio(&seed) {
                                        Ok(radio) => {
                                            send_worker_event(&ev_tx, WorkerEvent::RadioLoaded(radio));
                                        }
                                        Err(e) => report_api_err(&ev_tx, e),
                                    }
                                }
                            }
                        }
                        WorkerCmd::Search { query, ticket } => {
                            if let Some(ref api) = api {
                                let local_ticket = worker_search_gen.next();
                                match api.search_with_generation(
                                    &worker_search_gen,
                                    local_ticket,
                                    &query,
                                    &["track", "artist", "album", "playlist", "show"],
                                    10,
                                    0,
                                ) {
                                    Ok(Some(res)) => {
                                        send_worker_event(&ev_tx, WorkerEvent::SearchLoaded {
                                            ticket,
                                            results: res,
                                        });
                                    }
                                    Ok(None) => {}
                                    Err(e) => report_api_err(&ev_tx, e),
                                }
                            }
                        }
                        WorkerCmd::FetchLyrics(q) => {
                            let tid = q.track_id.clone();
                            let lyr = lyrics_fetcher
                                .as_ref()
                                .and_then(|lf| lf.fetch(&q).ok().flatten());
                            send_worker_event(&ev_tx, WorkerEvent::LyricsLoaded {
                                track_id: tid,
                                lyrics: lyr,
                            });
                        }
                        WorkerCmd::PollPlayback => {
                            if let Some(ref api) = api {
                                match api.get_playback_state() {
                                    Ok(pb) => {
                                        if let Some(ref st) = pb {
                                            if let Some(ref dev) = st.device {
                                                if !dev.id.is_empty() {
                                                    active_device_id = Some(dev.id.clone());
                                                }
                                            }
                                        }
                                        send_worker_event(&ev_tx, WorkerEvent::PlaybackPolled(pb));
                                    }
                                    Err(e) => report_api_err(&ev_tx, e),
                                }
                            }
                        }
                        WorkerCmd::CheckTrackLiked(track_id) => {
                            if let Some(ref api) = api {
                                if !track_id.is_empty() {
                                    if let Ok(flags) = api.check_saved_tracks(&[track_id.as_str()]) {
                                        if let Some(&is_liked) = flags.first() {
                                            send_worker_event(&ev_tx, WorkerEvent::TrackLikedChecked {
                                                track_id,
                                                liked: is_liked,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        WorkerCmd::FetchArtistPage(artist_id) => {
                            if let Some(ref api) = api {
                                match api.fetch_artist_page(&artist_id) {
                                    Ok(page) => {
                                        send_worker_event(&ev_tx, WorkerEvent::ArtistPageLoaded(page));
                                    }
                                    Err(e) => report_api_err(&ev_tx, e),
                                }
                            }
                        }
                        WorkerCmd::SetFollowArtist { artist_id, follow } => {
                            if let Some(ref api) = api {
                                match api.set_following_artist(&artist_id, follow) {
                                    Ok(()) => {
                                        send_worker_event(&ev_tx, WorkerEvent::ArtistFollowToggled {
                                            artist_id,
                                            following: follow,
                                            ok: true,
                                        });
                                    }
                                    Err(e) => {
                                        send_worker_event(&ev_tx, WorkerEvent::ArtistFollowToggled {
                                            artist_id,
                                            following: follow,
                                            ok: false,
                                        });
                                        report_api_err(&ev_tx, e);
                                    }
                                }
                            }
                        }
                        WorkerCmd::AddTrackToPlaylist {
                            playlist_id,
                            playlist_name,
                            track_uri,
                        } => {
                            if let Some(ref api) = api {
                                match api.add_track_to_playlist(&playlist_id, &track_uri) {
                                    Ok(()) => {
                                        send_worker_event(&ev_tx, WorkerEvent::PlaylistTrackMutated {
                                            playlist_name,
                                            added: true,
                                            ok: true,
                                        });
                                    }
                                    Err(e) => {
                                        send_worker_event(&ev_tx, WorkerEvent::PlaylistTrackMutated {
                                            playlist_name,
                                            added: true,
                                            ok: false,
                                        });
                                        report_api_err(&ev_tx, e);
                                    }
                                }
                            }
                        }
                        WorkerCmd::RemoveTrackFromPlaylist {
                            playlist_id,
                            track_uri,
                        } => {
                            if let Some(ref api) = api {
                                match api.remove_track_from_playlist(&playlist_id, &track_uri) {
                                    Ok(()) => {
                                        send_worker_event(&ev_tx, WorkerEvent::PlaylistTrackMutated {
                                            playlist_name: String::new(),
                                            added: false,
                                            ok: true,
                                        });
                                    }
                                    Err(e) => {
                                        send_worker_event(&ev_tx, WorkerEvent::PlaylistTrackMutated {
                                            playlist_name: String::new(),
                                            added: false,
                                            ok: false,
                                        });
                                        report_api_err(&ev_tx, e);
                                    }
                                }
                            }
                        }
                        WorkerCmd::ToggleLike {
                            track_id,
                            liked,
                            track,
                        } => {
                            if let Some(ref api) = api {
                                match api.set_track_liked(&track_id, liked) {
                                    Ok(()) => {
                                        send_worker_event(&ev_tx, WorkerEvent::LikeToggled {
                                            track_id,
                                            liked,
                                            track,
                                            ok: true,
                                        });
                                    }
                                    Err(e) => {
                                        send_worker_event(&ev_tx, WorkerEvent::LikeToggled {
                                            track_id,
                                            liked,
                                            track,
                                            ok: false,
                                        });
                                        report_api_err(&ev_tx, e);
                                    }
                                }
                            }
                        }
                        WorkerCmd::PlayUri(uri) => {
                            if let Some(ref api) = api {
                                tv_log::log_line("API", &format!("Web API PlayUri uri={}", uri));
                                let is_context = uri.starts_with("spotify:playlist:")
                                    || uri.starts_with("spotify:album:")
                                    || uri.starts_with("spotify:artist:")
                                    || uri.starts_with("spotify:show:");
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| {
                                        if is_context {
                                            a.play_uris(dev, None, Some(&uri), None)
                                        } else {
                                            a.play_uris(dev, Some(std::slice::from_ref(&uri)), None, None)
                                        }
                                    },
                                );
                            }
                        }
                        WorkerCmd::PlayUris(uris) => {
                            if let Some(ref api) = api {
                                if !uris.is_empty() {
                                    tv_log::log_line(
                                        "API",
                                        &format!("Web API PlayUris count={}", uris.len()),
                                    );
                                    run_with_device_fallback(
                                        api,
                                        &mut active_device_id,
                                        &ev_tx,
                                        |a, dev| a.play_uris(dev, Some(&uris), None, None),
                                    );
                                }
                            }
                        }
                        WorkerCmd::PlayCollectionShuffled(uri) => {
                            if let Some(ref api) = api {
                                tv_log::log_line(
                                    "API",
                                    &format!("Web API PlayCollectionShuffled uri={}", uri),
                                );
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| {
                                        let _ = a.set_shuffle(dev, true);
                                        a.play_uris(dev, None, Some(&uri), None)
                                    },
                                );
                            }
                        }
                        WorkerCmd::QueueUri(uri) => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.add_to_queue(dev, &uri),
                                );
                            }
                        }
                        WorkerCmd::TransferDevice(dev_id) => {
                            if let Some(ref api) = api {
                                active_device_id = Some(dev_id.clone());
                                if let Err(e) = api.transfer_playback(&dev_id, true) {
                                    report_api_err(&ev_tx, e);
                                }
                            }
                        }
                        WorkerCmd::Pause => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.pause(dev),
                                );
                            }
                        }
                        WorkerCmd::Resume => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.play_uris(dev, None, None, None),
                                );
                            }
                        }
                        WorkerCmd::NextTrack => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.next_track(dev),
                                );
                            }
                        }
                        WorkerCmd::PrevTrack => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.prev_track(dev),
                                );
                            }
                        }
                        WorkerCmd::SeekMs(ms) => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.seek(dev, ms),
                                );
                            }
                        }
                        WorkerCmd::SetVolume(vol) => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.set_volume(dev, vol),
                                );
                            }
                        }
                        WorkerCmd::SetShuffle(state) => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.set_shuffle(dev, state),
                                );
                            }
                        }
                        WorkerCmd::SetRepeat(mode) => {
                            if let Some(ref api) = api {
                                run_with_device_fallback(
                                    api,
                                    &mut active_device_id,
                                    &ev_tx,
                                    |a, dev| a.set_repeat(dev, mode),
                                );
                            }
                        }
                        WorkerCmd::ExchangePairing {
                            client_id,
                            code,
                            redirect_uri,
                            code_verifier,
                        } => {
                            if let Some(ref client) = http {
                                match probe_client_id(client.as_ref(), &client_id) {
                                    Ok(ClientIdProbe::UnknownClientId) => {
                                        send_worker_event(&ev_tx, WorkerEvent::AuthError(
                                            "Unknown Spotify Client ID".into(),
                                        ));
                                        continue;
                                    }
                                    Err(e) => {
                                        send_worker_event(&ev_tx, WorkerEvent::AuthError(e.to_string()));
                                        continue;
                                    }
                                    Ok(ClientIdProbe::Valid)
                                    | Ok(ClientIdProbe::Inconclusive) => {}
                                }
                                match exchange_code(
                                    client.as_ref(),
                                    &client_id,
                                    &code,
                                    &redirect_uri,
                                    &code_verifier,
                                ) {
                                    Ok(ts) => {
                                        tokens.set_token(ts.clone());
                                        send_worker_event(&ev_tx, WorkerEvent::AuthTokensUpdated(ts));
                                    }
                                    Err(e) => {
                                        send_worker_event(&ev_tx, WorkerEvent::AuthError(e.to_string()));
                                    }
                                }
                            }
                        }
                        WorkerCmd::ExchangePlaybackCode {
                            client_id,
                            code,
                            code_verifier,
                            redirect_uri,
                        } => {
                            if let Some(ref client) = http {
                                tv_log::log_line(
                                    "NATIVE",
                                    "Exchanging Spotify Playback OAuth code for streaming token",
                                );
                                match exchange_code(
                                    client.as_ref(),
                                    &client_id,
                                    &code,
                                    &redirect_uri,
                                    &code_verifier,
                                ) {
                                    Ok(ts) => {
                                        let _ = ev_tx
                                            .send(WorkerEvent::PlaybackTokenReady(ts.access_token));
                                    }
                                    Err(e) => {
                                        tv_log::log_line(
                                            "NATIVE",
                                            &format!("Playback OAuth exchange failed: {}", e),
                                        );
                                        send_worker_event(&ev_tx, WorkerEvent::AuthError(format!(
                                            "Playback auth failed: {}",
                                            e
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Self {
            tx: cmd_tx,
            rx: ev_rx,
            collection_gen,
            paginator,
            handle,
        }
    }

    fn current_collection_gen(&self) -> u64 {
        self.collection_gen.load(Ordering::Acquire)
    }

    fn next_collection_gen(&self) -> u64 {
        self.collection_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    fn cancel_collection_fetch(&self) {
        self.collection_gen.fetch_add(1, Ordering::AcqRel);
        self.paginator.cancel();
    }

    fn send(&self, cmd: WorkerCmd) {
        let _ = self.tx.send(cmd);
    }

    fn shutdown(&mut self) {
        let _ = self.tx.send(WorkerCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AppWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ============================================================================
// --self-test
// ============================================================================

fn sample_track(id: &str, name: &str, duration_ms: u32) -> Track {
    Track {
        id: id.to_string(),
        uri: format!("spotify:track:{}", id),
        name: name.to_string(),
        artists: vec![ArtistSummary {
            id: "art-1".into(),
            uri: "spotify:artist:art-1".into(),
            name: "SpotiRust Artist".into(),
        }],
        album: AlbumSummary {
            id: "alb-1".into(),
            uri: "spotify:album:alb-1".into(),
            name: "Test Album".into(),
            release_date: "2026-01-01".into(),
            total_tracks: 10,
            images: Vec::new(),
            artists: Vec::new(),
        },
        duration_ms,
        explicit: false,
        is_playable: true,
        preview_url: None,
        track_number: 1,
        liked: false,
    }
}

pub fn run_self_test() -> Result<()> {
    let tmp_dir = std::env::temp_dir().join(format!("spotirust_selftest_{}", now_ms()));
    std::fs::create_dir_all(&tmp_dir)?;

    // 1. AppConfig roundtrip
    let cfg_path = tmp_dir.join("config.json");
    let mut cfg = AppConfig::load_or_default(&cfg_path);
    cfg.device_name = "LG webOS Test TV".to_string();
    cfg.last_volume = 72;
    cfg.save(&cfg_path)?;
    let cfg_reloaded = AppConfig::load_or_default(&cfg_path);
    if cfg_reloaded.device_name != "LG webOS Test TV" || cfg_reloaded.last_volume != 72 {
        return Err(Error::InvalidInput("AppConfig roundtrip mismatch".into()));
    }

    // 2. PKCE + TokenManager
    let pkce = PkceSession::generate();
    let auth_url = pkce.default_authorize_url("test-client-id", "http://127.0.0.1:8989/callback");
    if !auth_url.contains("code_challenge_method=S256") || pkce.verifier.len() < 43 {
        return Err(Error::InvalidInput("PKCE challenge invalid".into()));
    }
    let tm = TokenManager::new(Some(TokenSet {
        client_id: "test-client-id".into(),
        access_token: "acc-1".into(),
        refresh_token: "ref-1".into(),
        expires_at_epoch: u64::MAX / 2,
        scope: "streaming".into(),
    }));
    let gen_before = tm.generation();
    tm.sign_out();
    if tm.generation() <= gen_before {
        return Err(Error::InvalidInput(
            "TokenManager sign_out generation did not advance".into(),
        ));
    }

    // 3. SmartQueue + optimistic UI mutation_seq guard + snapshot persistence
    let mut queue = SmartQueue::new();
    let t1 = sample_track("t1", "Track One", 180_000);
    let t2 = sample_track("t2", "Track Two", 200_000);
    let t3 = sample_track("t3", "Track Three", 210_000);
    queue.start_context(
        PlaybackContext {
            uri: "spotify:playlist:test".into(),
            kind: ContentKind::Playlist,
            title: "Test Mix".into(),
        },
        vec![t1.clone(), t2.clone()],
        0,
    );
    queue.add_to_queue(t3.clone(), now_ms());
    let seq_at_cmd = queue.mutation_seq;
    match queue.skip_next() {
        SkipOutcome::Play(next) if next.id == "t3" => {}
        _ => {
            return Err(Error::InvalidInput(
                "SmartQueue manual queue priority failed".into(),
            ))
        }
    }
    let stale_accepted = queue.reconcile_remote_state(
        seq_at_cmd,
        Some(t1),
        None,
        Vec::new(),
        RepeatMode::Off,
        false,
    );
    if stale_accepted {
        return Err(Error::InvalidInput(
            "SmartQueue accepted stale remote state".into(),
        ));
    }
    let snap_path = tmp_dir.join("queue.json");
    queue.save_snapshot(&snap_path)?;
    let restored = SmartQueue::load_snapshot(&snap_path)?;
    if restored.current.as_ref().map(|t| t.id.as_str()) != Some("t3") {
        return Err(Error::InvalidInput(
            "SmartQueue snapshot restore mismatch".into(),
        ));
    }

    // 4. LyricsFetcher LRC parsing + O(log n) active_line
    let lrc = "[00:05.00]First line\n[00:12.50]Second line\n[00:25.00]Third line\n";
    let lyrics = parse_lrc("t1", lrc, "self-test")
        .ok_or_else(|| Error::InvalidInput("LRC parse failed".into()))?;
    if active_line(&lyrics, 4_000).is_some()
        || active_line(&lyrics, 13_000) != Some(1)
        || active_line(&lyrics, 30_000) != Some(2)
    {
        return Err(Error::InvalidInput(
            "active_line binary search failed".into(),
        ));
    }

    // 5. Zeroconf DH + inner credential encrypt/decrypt
    let dh_tv = DhKeyPair::generate();
    let dh_phone = DhKeyPair::generate();
    let s1 = dh_tv.shared_secret(&dh_phone.public_key_bytes())?;
    let s2 = dh_phone.shared_secret(&dh_tv.public_key_bytes())?;
    if s1 != s2 {
        return Err(Error::InvalidInput(
            "Zeroconf DH shared secret mismatch".into(),
        ));
    }
    let cred = SpotifyCredential {
        username: "tv-user".into(),
        auth_type: 1,
        auth_data: vec![0xDE, 0xAD, 0xBE, 0xEF],
    };
    let blob = encrypt_inner_credential(&cred, "tv-device-1")?;
    let dec = decrypt_inner_credential(blob.as_bytes(), "tv-device-1", "tv-user")?;
    if dec != cred {
        return Err(Error::InvalidInput(
            "Zeroconf inner credential roundtrip failed".into(),
        ));
    }

    // 6. JamManager + QrCode
    let mut jam = JamManager::new();
    let sess = jam.start_jam("Living Room TV");
    let _guest = jam.join_guest("Phone Guest")?;
    let qr = jam.join_qr()?;
    if qr.size < 21 || sess.guests.is_empty() {
        return Err(Error::InvalidInput("JamManager / QrCode failed".into()));
    }

    // 7. AudioEngine (seek flush, 7s stall, ReplayGain)
    let mut audio = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
    audio.load_track("https://cdn.example/track.ogg", 180_000, 1_000)?;
    audio.play(1_000)?;
    audio.seek_ms(45_000, 1_500)?;
    if audio.seek_flush_count() != 1 || audio.interpolated_position_ms(1_500) != 45_000 {
        return Err(Error::InvalidInput(
            "AudioEngine seek flush failed".into(),
        ));
    }
    audio.set_volume(80.0)?;
    audio.set_replay_gain(-6.0, 1.0, true)?;
    let rg = compute_replay_gain(-6.0, 1.0, true);
    if (rg - 0.501_187_2).abs() > 0.01 || audio.effective_volume() >= 80.0 {
        return Err(Error::InvalidInput(
            "AudioEngine ReplayGain calculation failed".into(),
        ));
    }
    let mut stall_audio = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
    stall_audio.begin_loading("https://cdn.example/slow.ogg", 180_000, 2_000);
    let stall_events = stall_audio.tick(2_000 + STALL_THRESHOLD_MS + 100);
    if !stall_audio.is_stalled()
        || !stall_events
            .iter()
            .any(|e| matches!(e, AudioEvent::Stalled { .. }))
    {
        return Err(Error::InvalidInput(
            "AudioEngine 7s stall detection failed".into(),
        ));
    }

    // 8. UiState + build_ui_draw_list across all 11 screens
    for &screen in &ScreenId::ALL {
        let st = UiState::demo_for_screen(screen);
        let cmds = build_ui_draw_list(&st);
        if cmds.is_empty() {
            return Err(Error::InvalidInput(format!(
                "Screen {:?} produced empty DrawCmd list",
                screen
            )));
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    println!("SELF-TEST OK: all 11 screens & core subsystems verified (config, pkce/tokens, queue+seq, lyrics, zeroconf, jam+qr, audio, ui-11-screens)");
    Ok(())
}

// ============================================================================
// --render-screens <dir>
// ============================================================================

pub fn run_render_screens(out_dir: &Path) -> Result<Vec<PathBuf>> {
    let paths = render_all_demo_screens(out_dir)?;
    for p in &paths {
        println!("Rendered {}", p.display());
    }
    Ok(paths)
}

// ============================================================================
// --bench-budget
// ============================================================================

fn parse_proc_status_kb(key: &str) -> u64 {
    let text = match std::fs::read_to_string("/proc/self/status") {
        Ok(s) => s,
        Err(_) => return 0,
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let num_str = rest
                .trim_start_matches(':')
                .trim()
                .split_whitespace()
                .next()
                .unwrap_or("0");
            if let Ok(v) = num_str.parse::<u64>() {
                return v;
            }
        }
    }
    0
}

pub fn run_bench_budget() -> Result<BenchReport> {
    let mut surface = WebOsSurface::headless_with_size(NATIVE_WIDTH, NATIVE_HEIGHT);
    let font_alpha = spotirust_ui::font_atlas::decode_atlas_alpha();
    surface.upload_font_atlas(ATLAS_W, ATLAS_H, &font_alpha);
    let icon_rgba = build_icon_atlas_rgba();
    surface.upload_icon_atlas(ICON_ATLAS_W, ICON_ATLAS_H, &icon_rgba);

    let mut ui = UiState::demo_for_screen(ScreenId::Home);
    let mut audio = AudioEngine::new(HeadlessAudioBackend::new(), AudioQuality::High320);
    audio.load_track("https://cdn.example/bench.ogg", 210_000, 1_000)?;
    audio.play(1_000)?;

    let mut draw_list = DrawList::new();
    let frames = 120usize;

    // Warmup
    build_ui_draw_list_into(&ui, &mut draw_list);
    surface.build_batch_with_atlases(&draw_list.commands, glyph_lookup, icon_lookup);
    surface.flush(BG_BASE);

    let start = Instant::now();
    for i in 0..frames {
        ui.screen = ScreenId::ALL[i % ScreenId::ALL.len()];
        ui.tick(1.0 / 60.0);
        let _ = audio.tick(1_000 + (i as u64) * 16);
        ui.playback.progress_ms = audio.interpolated_position_ms(1_000 + (i as u64) * 16);
        build_ui_draw_list_into(&ui, &mut draw_list);
        surface.build_batch_with_atlases(&draw_list.commands, glyph_lookup, icon_lookup);
        surface.flush(BG_BASE);
    }
    let elapsed = start.elapsed();
    let avg_frame_ms = (elapsed.as_secs_f64() * 1000.0) / (frames as f64);

    let peak_rss_kb = parse_proc_status_kb("VmHWM");
    let current_rss_kb = parse_proc_status_kb("VmRSS");
    let effective_peak = if peak_rss_kb > 0 {
        peak_rss_kb
    } else {
        current_rss_kb
    };

    let report = BenchReport {
        peak_rss_kb: effective_peak,
        current_rss_kb,
        avg_frame_ms,
        frames_measured: frames,
    };

    println!(
        "BENCH-BUDGET: peak_rss={} KB ({:.2} MB), current_rss={} KB, avg_frame={:.3} ms/frame ({} frames)",
        report.peak_rss_kb,
        (report.peak_rss_kb as f64) / 1024.0,
        report.current_rss_kb,
        report.avg_frame_ms,
        report.frames_measured
    );

    if report.peak_rss_kb >= RSS_BUDGET_KB {
        return Err(Error::InvalidInput(format!(
            "Peak RSS {} KB exceeded 40 MB budget ({} KB)",
            report.peak_rss_kb, RSS_BUDGET_KB
        )));
    }
    if report.avg_frame_ms >= FRAME_BUDGET_MS {
        return Err(Error::InvalidInput(format!(
            "Average frame CPU time {:.3} ms exceeded 16.6 ms budget",
            report.avg_frame_ms
        )));
    }

    Ok(report)
}

// ============================================================================
// Normal TV Mode
// ============================================================================

fn resolve_app_dirs() -> (PathBuf, PathBuf) {
    let base = if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config").join("spotirust")
    } else {
        PathBuf::from("/tmp/spotirust")
    };
    let cache = base.join("cache");
    let _ = std::fs::create_dir_all(&cache);
    (base, cache)
}

fn is_session_supported_collection(uri: &str) -> bool {
    uri == "spotify:collection:tracks"
        || uri.starts_with("spotify:album:")
        || uri.starts_with("spotify:playlist:")
}

fn dispatch_collection_fetch(
    uri: String,
    req_gen: u64,
    native_connected: bool,
    native_player: &Option<NativePlayerHandle>,
    worker: &AppWorker,
) {
    if native_connected && is_session_supported_collection(&uri) {
        if let Some(ref np) = native_player {
            np.send(NativeCmd::SessionFetchCollection { uri, req_gen });
            return;
        }
    }
    worker.send(WorkerCmd::FetchCollectionTracks { uri, req_gen });
}

fn dispatch_navigate_lazy_fetch(
    screen: ScreenId,
    ui: &UiState,
    worker: &AppWorker,
    native_connected: bool,
    native_player: &Option<NativePlayerHandle>,
) {
    match screen {
        ScreenId::Devices => worker.send(WorkerCmd::FetchDevices),
        ScreenId::Library => {
            worker.send(WorkerCmd::FetchLibrary);
            if native_connected && ui.liked_tracks.is_empty() {
                if let Some(ref np) = native_player {
                    np.send(NativeCmd::SessionFetchCollection {
                        uri: "spotify:collection:tracks".to_string(),
                        req_gen: 0,
                    });
                }
            }
        }
        ScreenId::Queue => {
            if !native_connected {
                worker.send(WorkerCmd::FetchQueue);
            }
        }
        ScreenId::Lyrics => {
            if ui.lyrics.lines.is_empty() {
                if let Some(ref tr) = ui.playback.track {
                    let artist_name = tr
                        .artists
                        .first()
                        .map(|a| a.name.clone())
                        .unwrap_or_default();
                    worker.send(WorkerCmd::FetchLyrics(LyricsQuery {
                        track_id: tr.id.clone(),
                        artist: artist_name,
                        title: tr.name.clone(),
                        album: tr.album.name.clone(),
                        duration_ms: tr.duration_ms,
                    }));
                }
            }
        }
        ScreenId::Radio => {
            if ui.radio.tracks.is_empty() {
                worker.send(WorkerCmd::FetchRadio {
                    seed_uri: String::new(),
                    fallback_track: ui.playback.track.clone(),
                });
            }
        }
        _ => {}
    }
}

fn interpolate_remote_progress(
    polled_progress_ms: u32,
    last_poll_ms: u64,
    now_ms: u64,
    duration_ms: u32,
) -> u32 {
    let elapsed = now_ms.saturating_sub(last_poll_ms).min(u32::MAX as u64) as u32;
    let advanced = polled_progress_ms.saturating_add(elapsed);
    if duration_ms > 0 {
        advanced.min(duration_ms)
    } else {
        advanced
    }
}

fn apply_api_failure(
    failure: ApiFailure,
    ui: &mut UiState,
    tokens: &TokenManager,
    now_ms: u64,
) -> (bool, bool) {
    // Returns (need_login_pairing_server, need_fetch_devices)
    match failure {
        ApiFailure::Unauthorized(msg) => {
            tokens.sign_out();
            ui.screen = ScreenId::Login;
            ui.focus = UiState::default_focus_for(ScreenId::Login);
            ui.client_id_status = msg;
            ui.set_status("Session expired. Please sign in again.", now_ms, 8_000);
            (true, false)
        }
        ApiFailure::RateLimited { retry_after_secs } => {
            ui.set_rate_limit(now_ms.saturating_add(retry_after_secs.saturating_mul(1_000)));
            ui.set_status(format!("Spotify API rate-limited ({}s)", retry_after_secs), now_ms, retry_after_secs.saturating_mul(1_000));
            (false, false)
        }
        ApiFailure::QuotaExhausted => {
            ui.set_rate_limit(now_ms.saturating_add(60_000));
            let msg = match ui.ui_lang {
                spotirust_core::i18n::Lang::Ru => {
                    "Квота Spotify Web API исчерпана — используется кэш и сессия ТВ"
                }
                spotirust_core::i18n::Lang::En => {
                    "Spotify Web API quota exhausted — using local cache & TV session"
                }
            };
            ui.set_status(msg, now_ms, 8_000);
            (false, false)
        }
        ApiFailure::Network(_) => {
            ui.set_offline(true);
            ui.set_status("Offline — check TV network connection", now_ms, 5_000);
            (false, false)
        }
        ApiFailure::NoActiveDevice => {
            ui.set_status(
                "No active Spotify device. Open Spotify on your phone or wait for LG TV Audio.",
                now_ms,
                6_000,
            );
            ui.navigate(ScreenId::Devices);
            (false, true)
        }
        ApiFailure::Other(msg) => {
            ui.set_status(msg, now_ms, 4_000);
            (false, false)
        }
    }
}

fn is_matching_local_tv(
    dev: &ConnectDevice,
    native_device_id: Option<&str>,
    tv_name: &str,
) -> bool {
    if dev.is_local_tv {
        return true;
    }
    if let Some(nid) = native_device_id {
        if !nid.is_empty() && dev.id == nid {
            return true;
        }
    }
    !tv_name.is_empty()
        && dev.name.eq_ignore_ascii_case(tv_name)
        && dev.kind.eq_ignore_ascii_case("TV")
}

#[cfg(test)]
fn collect_liked_track_uris(ui: &UiState, shuffle: bool, seed: u64) -> Vec<String> {
    let source = if ui.collection_detail.uri == "spotify:collection:tracks"
        && !ui.collection_detail.tracks.is_empty()
    {
        &ui.collection_detail.tracks
    } else {
        &ui.liked_tracks
    };
    let mut uris: Vec<String> = source
        .iter()
        .filter(|tr| tr.is_playable && tr.uri.starts_with("spotify:track:"))
        .map(|tr| tr.uri.clone())
        .collect();
    if shuffle && uris.len() > 1 {
        let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
        if x == 0 {
            x = 0x517C_C1B7_2722_0A95;
        }
        for i in (1..uris.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let j = (x as usize) % (i + 1);
            uris.swap(i, j);
        }
    }
    uris
}

fn shuffle_tracks_in_place(tracks: &mut [Track], seed: u64) {
    if tracks.len() <= 1 {
        return;
    }
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    if x == 0 {
        x = 0x517C_C1B7_2722_0A95;
    }
    for i in (1..tracks.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x as usize) % (i + 1);
        tracks.swap(i, j);
    }
}

fn collect_collection_tracks(ui: &UiState, uri: &str, shuffle: bool, seed: u64) -> Vec<Track> {
    let source: &[Track] = if uri == "spotify:collection:tracks" {
        if ui.collection_detail.uri == "spotify:collection:tracks"
            && !ui.collection_detail.tracks.is_empty()
        {
            &ui.collection_detail.tracks
        } else {
            &ui.liked_tracks
        }
    } else if ui.collection_detail.uri == uri && !ui.collection_detail.tracks.is_empty() {
        &ui.collection_detail.tracks
    } else {
        &[]
    };
    let mut tracks: Vec<Track> = source
        .iter()
        .filter(|tr| tr.is_playable && tr.uri.starts_with("spotify:track:"))
        .cloned()
        .collect();
    if shuffle {
        shuffle_tracks_in_place(&mut tracks, seed);
    }
    tracks
}

/// Synchronizes `ui.queue_up_next` from `SmartQueue` (single source of truth)
/// and preloads artwork for the next track to play.
fn sync_ui_queue_from_smart_queue(
    ui: &mut UiState,
    queue: &SmartQueue,
    surface: &WebOsSurface,
    img_pool: &ImageDecoderPool,
    artwork_urls: &mut HashMap<u64, String>,
) {
    ui.queue_up_next = queue.display_tracks(50);
    for next_tr in ui.queue_up_next.iter().take(8) {
        if let Some(url) = next_tr.album.best_image_url() {
            register_and_enqueue_art(surface, img_pool, artwork_urls, url);
        }
    }
}

/// Resolves a `Track` from currently loaded UI lists by Spotify URI, falling back to a minimal
/// `Track` constructed from the URI so manual queueing always works even for uncached tracks.
fn find_track_by_uri(ui: &UiState, uri: &str) -> Track {
    let search_slices: [&[Track]; 6] = [
        &ui.collection_detail.tracks,
        &ui.artist_detail.page.top_tracks,
        &ui.liked_tracks,
        &ui.radio.tracks,
        &ui.search_results.tracks,
        &ui.queue_up_next,
    ];
    for slice in search_slices {
        if let Some(tr) = slice.iter().find(|t| t.uri == uri) {
            return tr.clone();
        }
    }
    if let Some(ref cur) = ui.playback.track {
        if cur.uri == uri {
            return cur.clone();
        }
    }
    let id = uri.rsplit(':').next().unwrap_or(uri).to_string();
    Track {
        id,
        uri: uri.to_string(),
        is_playable: true,
        ..Track::default()
    }
}

/// Sends `[current, playing_next..., next_up...]` (up to 200 URIs) to native `librespot` with
/// `spirc` shuffle OFF and repeat OFF so `SmartQueue` remains the sole owner of full-list
/// shuffle, repeat, and manual FIFO ordering without `spirc` looping a stale 200-URI slice.
fn dispatch_spirc_queue_window(
    np: &NativePlayerHandle,
    queue: &SmartQueue,
    expected_spirc_track_id: &mut Option<String>,
    spirc_loaded_remaining: &mut usize,
    spirc_queue_dirty: &mut bool,
) -> bool {
    let uris = queue.playback_uris_from_current(200);
    if uris.is_empty() {
        return false;
    }
    let count = uris.len();
    np.send(NativeCmd::SetShuffle(false));
    np.send(NativeCmd::SetRepeat(RepeatMode::Off));
    np.send(NativeCmd::PlayTrackList(uris));
    *expected_spirc_track_id = queue.current.as_ref().map(|t| t.id.clone());
    *spirc_loaded_remaining = count;
    *spirc_queue_dirty = false;
    true
}

/// Decides whether a `NativeEvent::EndOfTrack` should trigger `SmartQueue::on_track_ended()`.
///
/// - Drops stale `EndOfTrack` events while a newly dispatched `spirc` track list is still
///   activating (`expected_spirc_track_id.is_some()`), or when `track_id` does not match
///   `queue.current`.
/// - Leaves `RepeatMode::Context` to advance gaplessly inside the loaded `spirc` window until
///   `spirc_loaded_remaining <= 1` wraps the full context cleanly.
fn should_handle_native_end_of_track(
    track_id: &str,
    expected_spirc_track_id: Option<&str>,
    queue_current_id: Option<&str>,
    spirc_queue_dirty: bool,
    spirc_loaded_remaining: usize,
    repeat: RepeatMode,
) -> bool {
    if expected_spirc_track_id.is_some() {
        return false;
    }
    if !track_id.is_empty() && queue_current_id != Some(track_id) {
        return false;
    }
    spirc_queue_dirty || spirc_loaded_remaining <= 1 || repeat == RepeatMode::Track
}

/// Clears `active_pagination_uri` and `pending_play_collection` when a non-first-page
/// pagination error terminates the background paginator for the active generation.
fn apply_collection_pagination_ended(
    uri: &str,
    req_gen: u64,
    current_gen: u64,
    active_pagination_uri: &mut Option<String>,
    pending_play_collection: &mut Option<(String, bool)>,
) -> bool {
    if req_gen != current_gen {
        return false;
    }
    if active_pagination_uri.as_deref() == Some(uri) {
        *active_pagination_uri = None;
    }
    if pending_play_collection.as_ref().map(|(u, _)| u.as_str()) == Some(uri) {
        *pending_play_collection = None;
    }
    true
}

/// Clamps Library focus after mutating `ui.liked_tracks` and mirrors changes into
/// `ui.collection_detail` when Liked Songs is currently open as a CollectionDetail view.
fn sync_liked_tracks_ui_views(ui: &mut UiState) {
    ui.clamp_library_focus();
    if ui.collection_detail.uri == "spotify:collection:tracks" {
        ui.collection_total = ui.liked_tracks.len();
        ui.set_collection_tracks("spotify:collection:tracks", ui.liked_tracks.clone());
    }
}

fn should_route_to_native_player(
    native_player: &Option<NativePlayerHandle>,
    native_connected: bool,
    ui: &UiState,
) -> bool {
    if !native_connected || native_player.is_none() {
        return false;
    }
    match ui.playback.device.as_ref() {
        Some(dev) => dev.is_local_tv,
        None => !ui.devices.iter().any(|d| d.is_active && !d.is_local_tv),
    }
}

/// Computes the exact deadline-based `SDL_WaitEventTimeout` sleep interval (ms).
/// Because worker results and decoded textures wake the SDL loop immediately via
/// `spotirust_webos::wake_event_loop()`, idle and background states sleep up to
/// `IDLE_WAIT_MAX_MS` (5 s) / `BACKGROUND_WAIT_MAX_MS` (30 s) clamped only by the
/// earliest scheduled deadline (animation frame, 250 ms progress bucket, search
/// debounce, Web API poll, toast expiry, or rate-limit expiry).
#[allow(clippy::too_many_arguments)]
fn compute_wait_timeout_ms(
    is_animating: bool,
    more_textures_pending: bool,
    backgrounded: bool,
    is_playing: bool,
    has_track: bool,
    screen: ScreenId,
    progress_ms: u32,
    search_debounce_remaining_ms: Option<u64>,
    next_poll_ms: Option<u64>,
    status_expires_ms: u64,
    rate_limit_until_ms: u64,
    now_ms: u64,
    frame_elapsed_ms: u64,
) -> i32 {
    if backgrounded {
        let mut wait_ms = BACKGROUND_WAIT_MAX_MS;
        if let Some(poll_ms) = next_poll_ms {
            wait_ms = wait_ms.min(poll_ms.max(16));
        }
        return wait_ms.saturating_sub(frame_elapsed_ms).max(1) as i32;
    }
    if is_animating || more_textures_pending {
        return 16u64.saturating_sub(frame_elapsed_ms).max(1) as i32;
    }
    if is_playing && has_track && matches!(screen, ScreenId::Lyrics | ScreenId::NowPlaying) {
        return 16u64.saturating_sub(frame_elapsed_ms).max(1) as i32;
    }
    let mut wait_ms: u64 = if matches!(screen, ScreenId::Login | ScreenId::Devices) {
        MDNS_POLL_INTERVAL_MS
    } else {
        IDLE_WAIT_MAX_MS
    };
    if is_playing && has_track && screen.has_left_rail() {
        let next_bucket_ms = (250 - (progress_ms % 250)) as u64;
        wait_ms = wait_ms.min(next_bucket_ms.max(16));
    }
    if let Some(debounce_ms) = search_debounce_remaining_ms {
        wait_ms = wait_ms.min(debounce_ms.max(1));
    }
    if let Some(poll_ms) = next_poll_ms {
        wait_ms = wait_ms.min(poll_ms.max(16));
    }
    if status_expires_ms > now_ms {
        wait_ms = wait_ms.min((status_expires_ms - now_ms).max(16));
    }
    if rate_limit_until_ms > now_ms {
        wait_ms = wait_ms.min((rate_limit_until_ms - now_ms).max(16));
    }
    wait_ms.saturating_sub(frame_elapsed_ms).max(1) as i32
}

pub fn run_tv_app() -> Result<()> {
    tv_log::set_phase(tv_log::PHASE_CONFIG_LOAD);
    let (config_dir, cache_dir) = resolve_app_dirs();
    tv_log::add_secondary_log_dir(&config_dir);
    let config_path = config_dir.join("config.json");
    let queue_path = config_dir.join("queue_snapshot.json");

    let mut config = AppConfig::load_or_default(&config_path);
    let http = HttpClient::new().ok().map(Arc::new);

    let initial_tokens = TokenSet::from_config(&config);
    let tokens = Arc::new(TokenManager::new(initial_tokens));
    let mut queue = SmartQueue::load_snapshot(&queue_path).unwrap_or_else(|_| SmartQueue::new());
    tv_log::set_phase(tv_log::PHASE_AUDIO_INIT);
    tv_log::log_line(
        "BOOT",
        &format!(
            "config_dir={} native_playback={}",
            config_dir.display(),
            NativePlayerHandle::is_supported()
        ),
    );
    let audio_backend: Box<dyn AudioBackend> = if NativePlayerHandle::is_supported() {
        tv_log::log_line("AUDIO", "Using HeadlessAudioBackend on UI thread (librespot owns NDL)");
        Box::new(HeadlessAudioBackend::new())
    } else {
        tv_log::log_line("AUDIO", "Opening WebOsAudioBackend on UI thread (com.spotirust.app)");
        Box::new(WebOsAudioBackend::new("com.spotirust.app"))
    };
    let mut audio = AudioEngine::new(
        audio_backend,
        parse_audio_quality(&config.audio_quality),
    );
    let _ = audio.set_volume(config.last_volume as f32);
    let _ = audio.set_replay_gain(0.0, 1.0, config.normalize_volume);

    let lan_ip = detect_lan_ip();
    let lan_ipv4 = lan_ip.parse::<Ipv4Addr>().unwrap_or(Ipv4Addr::LOCALHOST);

    let zc_cfg = ZeroconfConfig {
        remote_name: config.device_name.clone(),
        ..ZeroconfConfig::default()
    };
    let zc_device_id = zc_cfg.device_id.clone();
    let mdns = MdnsBroadcaster::new(&zc_cfg, lan_ipv4);
    let _ = mdns.announce_once();
    let mut zeroconf =
        ZeroconfServer::start(zc_cfg, Ipv4Addr::UNSPECIFIED, config.client_id.clone()).ok();
    if let Some(ref zc) = zeroconf {
        zc.set_event_callback(|_| spotirust_webos::wake_event_loop());
    }

    let jam_mgr = Arc::new(Mutex::new(JamManager::new()));
    let mut jam_http =
        JamInviteResponder::start(Arc::clone(&jam_mgr), Ipv4Addr::UNSPECIFIED, 0).ok();

    let mut pairing_server: Option<TvPairingServer> = None;
    let mut pairing_rx = None;
    {
        let initial_cid = if config.client_id.is_empty() {
            None
        } else {
            Some(config.client_id.as_str())
        };
        match TvPairingServer::start(8989, initial_cid) {
            Ok((srv, rx)) => {
                srv.set_log_provider(Arc::new(tv_log::recent_lines));
                srv.set_waker(Arc::new(spotirust_webos::wake_event_loop));
                tv_log::log_line(
                    "BOOT",
                    &format!("Local web diagnostics & setup: http://{}:8989/", lan_ip),
                );
                pairing_server = Some(srv);
                pairing_rx = Some(rx);
            }
            Err(err) => {
                tv_log::log_line(
                    "BOOT",
                    &format!("Failed to start local HTTP server on :8989: {}", err),
                );
            }
        }
    }

    let mut ui = UiState::new();
    ui.crossfade_secs = config.crossfade_secs;
    ui.ui_lang = config.language;
    let mut liked_track_ids: HashSet<String> = HashSet::new();
    let mut spirc_queue_dirty = false;
    let mut expected_spirc_track_id: Option<String> = None;
    let mut spirc_loaded_remaining: usize = 0;
    let mut active_pagination_uri: Option<String> = None;
    let mut pending_play_collection: Option<(String, bool)> = None;
    let mut pending_autoplay_radio = false;
    let mut last_radio_seed = String::new();
    let mut liked_songs_fully_paginated = false;
    let mut accent_cache: HashMap<u64, [u8; 3]> = HashMap::new();
    let mut palette_cache: HashMap<u64, ([u8; 3], [u8; 3], [u8; 3])> = HashMap::new();
    let mut artwork_urls: HashMap<u64, String> = HashMap::with_capacity(256);
    if let Some(ref jh) = jam_http {
        let jam_port = jh.local_addr().port();
        ui.jam.join_url = format!("http://{}:{}/jam/join", lan_ip, jam_port);
        ui.jam.host_name = config.device_name.clone();
    }
    if tokens.current_token().is_some() {
        ui.screen = ScreenId::Home;
        ui.focus = UiState::default_focus_for(ScreenId::Home);
    } else if let Some(ref srv) = pairing_server {
        ui.login_pairing_url = srv.pairing_url(&lan_ip);
        ui.login_auth_url = ui.login_pairing_url.clone();
    }

    tv_log::set_phase(tv_log::PHASE_SURFACE_OPEN);
    tv_log::log_line("SURFACE", "Opening WebOsSurface (1280x720 fullscreen)");
    let mut surface = WebOsSurface::open_or_headless("SpotiRust", NATIVE_WIDTH, NATIVE_HEIGHT, true);
    tv_log::set_phase(tv_log::PHASE_ATLAS_UPLOAD);
    let mut dynamic_font = spotirust_ui::dynamic_font::DynamicFontAtlas::new();
    surface.upload_font_atlas(
        dynamic_font.width(),
        dynamic_font.height(),
        dynamic_font.pixels(),
    );
    surface.upload_icon_atlas(ICON_ATLAS_W, ICON_ATLAS_H, &build_icon_atlas_rgba());
    tv_log::log_line("SURFACE", "Font and icon atlases uploaded");

    tv_log::set_phase(tv_log::PHASE_NATIVE_PLAYER_START);
    let mut native_player: Option<NativePlayerHandle> = None;
    let mut native_connected = false;
    let mut native_device_id: Option<String> = None;
    if NativePlayerHandle::is_supported() {
        if tokens.current_token().is_some() {
            tv_log::log_line(
                "NATIVE",
                "Launching NativePlayerHandle::start_with_config_dir (cache/playback-grant mode)",
            );
            ui.connection_status = "Connecting to LG TV Audio...".into();
            native_player = Some(NativePlayerHandle::start_with_config_dir(
                String::new(),
                config.device_name.clone(),
                zc_device_id.clone(),
                Some(config_dir.clone()),
            ));
        } else {
            ui.connection_status = "Sign in to connect".into();
            tv_log::log_line("AUTH", "No saved token; showing login QR screen");
        }
    } else {
        ui.connection_status = "Web API Remote".into();
    }
    let mut logged_first_frame = false;
    let mut logged_tex_uploads: u32 = 0;

    let mut img_pool = ImageDecoderPool::start_with_cache(http.clone(), Some(config_dir.join("art_cache")));
    let mut worker = AppWorker::start(http, Arc::clone(&tokens), cache_dir);
    if tokens.current_token().is_some() {
        worker.send(WorkerCmd::FetchHomeAndProfile);
        if native_player.is_none() {
            worker.send(WorkerCmd::FetchDevices);
        }
    }

    let mut scheduler = PollingScheduler::new();
    let mut poll_in_flight_since: Option<Instant> = None;
    let mut draw_list = DrawList::new();
    let running = Arc::new(AtomicBool::new(true));
    let mut last_frame = Instant::now();
    let mut last_lyric_track_id = String::new();
    let mut last_cover_tid: u64 = 0;
    let mut pending_event: Option<PlatformEvent> = None;
    let mut pending_search: Option<(String, u64, Instant)> = None;
    let mut pairing_restart_rx = None;
    let mut muted = false;
    let mut pre_mute_volume: u8 = config.last_volume.max(10);
    let mut last_playback_poll_ms: u64 = now_ms();
    let mut last_polled_progress_ms: u32 = 0;
    let mut last_mdns_poll_ms: u64 = now_ms();
    let mut last_mdns_announce_ms: u64 = now_ms();
    let mut dirty = true;
    let mut backgrounded = false;
    let mut was_animating = false;
    let mut last_progress_bucket: u32 = u32::MAX;
    let mut ui_actions: Vec<UiAction> = Vec::with_capacity(8);

    while running.load(Ordering::Acquire) {
        let frame_start = Instant::now();
        let dt = frame_start.duration_since(last_frame).as_secs_f32().min(0.1);
        last_frame = frame_start;
        let t_ms = now_ms();

        // 1. Drain ALL pending SDL/remote events in a tight non-blocking batch before rendering
        let mut drained_events = 0usize;
        while drained_events < MAX_EVENTS_PER_BATCH {
            let ev = match pending_event.take().or_else(|| surface.poll_event()) {
                Some(ev) => ev,
                None => break,
            };
            drained_events += 1;
            match ev {
                PlatformEvent::Quit => {
                    running.store(false, Ordering::Release);
                    break;
                }
                PlatformEvent::Background => {
                    backgrounded = true;
                    scheduler.set_backgrounded(true);
                }
                PlatformEvent::Foreground => {
                    backgrounded = false;
                    dirty = true;
                    scheduler.set_backgrounded(false);
                }
                _ => {
                    if ui.handle_event_into(ev, &mut ui_actions) {
                        dirty = true;
                    }
                    let mut radio_fetch_sent_this_batch = false;
                    for action in ui_actions.drain(..) {
                        match action {
                            UiAction::Navigate(screen) => {
                                tv_log::log_line("ACTION", &format!("Navigate -> {:?}", screen));
                                if ui.screen != screen {
                                    ui.navigate(screen);
                                }
                                // Keep background pagination alive if it is populating the actively
                                // playing queue context or a pending collection playback request.
                                if screen != ScreenId::CollectionDetail {
                                    let keep_active_pagination = active_pagination_uri
                                        .as_deref()
                                        .map(|active_uri| {
                                            queue.context.as_ref().map(|c| c.uri.as_str())
                                                == Some(active_uri)
                                                || pending_play_collection
                                                    .as_ref()
                                                    .map(|(u, _)| u.as_str())
                                                    == Some(active_uri)
                                        })
                                        .unwrap_or(false);
                                    if !keep_active_pagination {
                                        worker.cancel_collection_fetch();
                                        active_pagination_uri = None;
                                    }
                                }
                                if !(screen == ScreenId::Radio && radio_fetch_sent_this_batch) {
                                    dispatch_navigate_lazy_fetch(
                                        screen,
                                        &ui,
                                        &worker,
                                        native_connected,
                                        &native_player,
                                    );
                                }
                            }
                            UiAction::OpenCollection {
                                uri,
                                title,
                                subtitle,
                                image_url,
                                kind,
                            } => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!("OpenCollection uri={} title={}", uri, title),
                                );
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &image_url);
                                let title = if uri == "spotify:collection:tracks" {
                                    spotirust_core::i18n::strings(config.language)
                                        .library_liked_songs
                                        .to_string()
                                } else {
                                    title
                                };
                                // `handle_event_into` already opened CollectionDetail and seeded Liked Songs;
                                // only populate here if an external action triggered OpenCollection directly.
                                if ui.screen != ScreenId::CollectionDetail
                                    || ui.collection_detail.uri != uri
                                {
                                    ui.open_collection(
                                        uri.clone(),
                                        title.clone(),
                                        subtitle,
                                        image_url,
                                        kind,
                                    );
                                    if uri == "spotify:collection:tracks"
                                        && !ui.liked_tracks.is_empty()
                                    {
                                        ui.set_collection_tracks(
                                            "spotify:collection:tracks",
                                            ui.liked_tracks.clone(),
                                        );
                                    }
                                } else if uri == "spotify:collection:tracks" {
                                    ui.collection_detail.title = title;
                                }
                                if uri == "spotify:collection:tracks" {
                                    for tr in ui.collection_detail.tracks.iter().take(16) {
                                        if let Some(url) = tr.album.best_image_url() {
                                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                                        }
                                    }
                                }
                                let req_gen = worker.next_collection_gen();
                                active_pagination_uri = Some(uri.clone());
                                dispatch_collection_fetch(
                                    uri,
                                    req_gen,
                                    native_connected,
                                    &native_player,
                                    &worker,
                                );
                            }
                            UiAction::PlayCollectionShuffled(uri) => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!(
                                        "PlayCollectionShuffled uri={} native_connected={}",
                                        uri, native_connected
                                    ),
                                );
                                pending_autoplay_radio = false;
                                let s = spotirust_core::i18n::strings(config.language);
                                ui.playback.shuffle = true;
                                queue.shuffle = true;
                                let ctx_kind = if uri == "spotify:collection:tracks" {
                                    ContentKind::LikedSongs
                                } else {
                                    ui.collection_detail.kind
                                };
                                let ctx_title = if uri == "spotify:collection:tracks" {
                                    s.library_liked_songs.to_string()
                                } else if ui.collection_detail.uri == uri
                                    && !ui.collection_detail.title.is_empty()
                                {
                                    ui.collection_detail.title.clone()
                                } else {
                                    String::new()
                                };
                                let ctx = spotirust_core::models::PlaybackContext {
                                    uri: uri.clone(),
                                    title: ctx_title.clone(),
                                    kind: ctx_kind,
                                };
                                if !ctx_title.is_empty() {
                                    ui.playback.context = Some(ctx.clone());
                                }
                                let tracks = collect_collection_tracks(&ui, &uri, false, 0);
                                if !tracks.is_empty() {
                                    pending_play_collection = None;
                                    let start_idx = queue.pick_random_index(tracks.len(), t_ms);
                                    if let Some(chosen) = queue.start_context(ctx, tracks, start_idx) {
                                        ui.playback.track = Some(chosen);
                                        ui.sync_progress(0, true);
                                    }
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                ui.playback.is_playing = true;
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUris(
                                            queue.playback_uris_from_current(200),
                                        ));
                                    }
                                    // Kick off non-blocking background pagination if more tracks remain
                                    // and this URI is not already being paginated.
                                    let needs_more_pages = (uri == "spotify:collection:tracks"
                                        && !liked_songs_fully_paginated)
                                        || (ui.collection_detail.uri == uri
                                            && ui.collection_total
                                                > ui.collection_detail.tracks.len());
                                    if needs_more_pages
                                        && active_pagination_uri.as_deref() != Some(uri.as_str())
                                    {
                                        let req_gen = worker.next_collection_gen();
                                        active_pagination_uri = Some(uri.clone());
                                        dispatch_collection_fetch(
                                            uri,
                                            req_gen,
                                            native_connected,
                                            &native_player,
                                            &worker,
                                        );
                                    }
                                } else {
                                    // Collection tracks not yet loaded: start non-blocking pagination
                                    // (unless already in flight) and launch shuffled playback on page 1.
                                    pending_play_collection = Some((uri.clone(), true));
                                    if active_pagination_uri.as_deref() != Some(uri.as_str()) {
                                        let req_gen = worker.next_collection_gen();
                                        active_pagination_uri = Some(uri.clone());
                                        dispatch_collection_fetch(
                                            uri,
                                            req_gen,
                                            native_connected,
                                            &native_player,
                                            &worker,
                                        );
                                    }
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::Quit => {
                                tv_log::log_line("ACTION", "Quit");
                                running.store(false, Ordering::Release);
                            }
                            UiAction::OpenArtist {
                                artist_id,
                                name,
                                image_url,
                            } => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!("OpenArtist id={} name={}", artist_id, name),
                                );
                                register_and_enqueue_art(
                                    &surface,
                                    &img_pool,
                                    &mut artwork_urls,
                                    &image_url,
                                );
                                ui.open_artist(artist_id.clone(), name, image_url);
                                if !artist_id.is_empty() {
                                    if native_connected {
                                        if let Some(ref np) = native_player {
                                            np.send(NativeCmd::SessionFetchArtistPage(artist_id));
                                        } else {
                                            worker.send(WorkerCmd::FetchArtistPage(artist_id));
                                        }
                                    } else {
                                        worker.send(WorkerCmd::FetchArtistPage(artist_id));
                                    }
                                }
                            }
                            UiAction::ToggleFollowArtist {
                                artist_id,
                                currently_following,
                            } => {
                                let target_follow = !currently_following;
                                if ui.artist_detail.artist_id == artist_id {
                                    ui.artist_detail.page.is_following = target_follow;
                                }
                                worker.send(WorkerCmd::SetFollowArtist {
                                    artist_id,
                                    follow: target_follow,
                                });
                            }
                            UiAction::PlayArtistTopTracks {
                                artist_id,
                                start_index,
                                shuffle,
                            } => {
                                pending_autoplay_radio = false;
                                let tracks: Vec<Track> = ui
                                    .artist_detail
                                    .page
                                    .top_tracks
                                    .iter()
                                    .filter(|t| t.is_playable && !t.uri.is_empty())
                                    .cloned()
                                    .collect();
                                if !tracks.is_empty() {
                                    let ctx = PlaybackContext {
                                        uri: format!("spotify:artist:{}", artist_id),
                                        title: ui.artist_detail.page.artist.name.clone(),
                                        kind: ContentKind::Artist,
                                    };
                                    ui.playback.context = Some(ctx.clone());
                                    ui.playback.shuffle = shuffle;
                                    queue.shuffle = shuffle;
                                    let idx = if shuffle {
                                        queue.pick_random_index(tracks.len(), t_ms)
                                    } else {
                                        start_index.min(tracks.len().saturating_sub(1))
                                    };
                                    if let Some(chosen) = queue.start_context(ctx, tracks, idx) {
                                        ui.playback.track = Some(chosen);
                                        ui.sync_progress(0, true);
                                    }
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                ui.playback.is_playing = true;
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUris(
                                            queue.playback_uris_from_current(200),
                                        ));
                                    }
                                    scheduler.on_user_command(frame_start);
                                }
                            }
                            UiAction::PlayTrackNext(track) => {
                                let s = spotirust_core::i18n::strings(config.language);
                                let track_name = track.name.clone();
                                queue.push_play_next(track);
                                sync_ui_queue_from_smart_queue(
                                    &mut ui,
                                    &queue,
                                    &surface,
                                    &img_pool,
                                    &mut artwork_urls,
                                );
                                spirc_queue_dirty = true;
                                ui.set_status(
                                    format!("{}: {}", s.menu_play_next, track_name),
                                    t_ms,
                                    2_800,
                                );
                            }
                            UiAction::AddTrackToQueue(track) => {
                                let s = spotirust_core::i18n::strings(config.language);
                                let uri = track.uri.clone();
                                queue.add_to_queue(track, t_ms);
                                sync_ui_queue_from_smart_queue(
                                    &mut ui,
                                    &queue,
                                    &surface,
                                    &img_pool,
                                    &mut artwork_urls,
                                );
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    spirc_queue_dirty = true;
                                } else {
                                    worker.send(WorkerCmd::QueueUri(uri));
                                }
                                ui.set_status(s.queue_added_toast, t_ms, 2_800);
                            }
                            UiAction::ToggleLikeTrack(mut track) => {
                                let s = spotirust_core::i18n::strings(config.language);
                                let currently_liked = track.liked
                                    || liked_track_ids.contains(&track.id)
                                    || ui.liked_tracks.iter().any(|lt| lt.id == track.id);
                                let new_liked = !currently_liked;
                                track.liked = new_liked;
                                if new_liked {
                                    liked_track_ids.insert(track.id.clone());
                                    if !ui.liked_tracks.iter().any(|lt| lt.id == track.id) {
                                        ui.liked_tracks.insert(0, track.clone());
                                    }
                                    ui.set_status(s.player_like_added, t_ms, 2_500);
                                } else {
                                    liked_track_ids.remove(&track.id);
                                    ui.liked_tracks.retain(|lt| lt.id != track.id);
                                    ui.set_status(s.player_like_removed, t_ms, 2_500);
                                }
                                if let Some(ref mut cur) = ui.playback.track {
                                    if cur.id == track.id {
                                        cur.liked = new_liked;
                                    }
                                }
                                for t in &mut ui.collection_detail.tracks {
                                    if t.id == track.id {
                                        t.liked = new_liked;
                                    }
                                }
                                for t in &mut ui.artist_detail.page.top_tracks {
                                    if t.id == track.id {
                                        t.liked = new_liked;
                                    }
                                }
                                sync_liked_tracks_ui_views(&mut ui);
                                worker.send(WorkerCmd::ToggleLike {
                                    track_id: track.id.clone(),
                                    liked: new_liked,
                                    track: Some(track),
                                });
                            }
                            UiAction::AddTrackToPlaylist {
                                playlist_id,
                                playlist_name,
                                track_uri,
                            } => {
                                let s = spotirust_core::i18n::strings(config.language);
                                ui.set_status(
                                    format!("{} — {}", s.menu_add_to_playlist, playlist_name),
                                    t_ms,
                                    2_800,
                                );
                                worker.send(WorkerCmd::AddTrackToPlaylist {
                                    playlist_id,
                                    playlist_name,
                                    track_uri,
                                });
                            }
                            UiAction::RemoveTrackFromPlaylist {
                                playlist_id,
                                track_uri,
                            } => {
                                let expected_uri = format!("spotify:playlist:{}", playlist_id);
                                if ui.collection_detail.uri == expected_uri {
                                    ui.collection_detail
                                        .tracks
                                        .retain(|t| t.uri != track_uri);
                                    ui.collection_total = ui.collection_detail.tracks.len();
                                    let len = ui.collection_detail.tracks.len();
                                    if let spotirust_ui::FocusZone::CollectionTrack(idx) = ui.focus {
                                        if len == 0 {
                                            ui.focus = spotirust_ui::FocusZone::CollectionAction(0);
                                        } else if idx >= len {
                                            ui.focus =
                                                spotirust_ui::FocusZone::CollectionTrack(len - 1);
                                        }
                                    }
                                }
                                worker.send(WorkerCmd::RemoveTrackFromPlaylist {
                                    playlist_id,
                                    track_uri,
                                });
                            }
                            UiAction::OpenAlbumFromTrack(track) => {
                                if !track.album.id.is_empty() {
                                    let uri = format!("spotify:album:{}", track.album.id);
                                    let title = track.album.name.clone();
                                    let subtitle = track.artists_display();
                                    let image_url = track
                                        .album
                                        .best_image_url()
                                        .unwrap_or("")
                                        .to_string();
                                    register_and_enqueue_art(
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                        &image_url,
                                    );
                                    ui.open_collection(
                                        uri.clone(),
                                        title,
                                        subtitle,
                                        image_url,
                                        ContentKind::Album,
                                    );
                                    let req_gen = worker.next_collection_gen();
                                    active_pagination_uri = Some(uri.clone());
                                    dispatch_collection_fetch(
                                        uri,
                                        req_gen,
                                        native_connected,
                                        &native_player,
                                        &worker,
                                    );
                                }
                            }
                            UiAction::Play => {
                                ui.playback.is_playing = true;
                                last_playback_poll_ms = t_ms;
                                last_polled_progress_ms = ui.playback.progress_ms;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::Resume);
                                    }
                                } else {
                                    let _ = audio.play(t_ms);
                                    worker.send(WorkerCmd::Resume);
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::Pause => {
                                ui.playback.is_playing = false;
                                last_playback_poll_ms = t_ms;
                                last_polled_progress_ms = ui.playback.progress_ms;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::Pause);
                                    }
                                } else {
                                    let _ = audio.pause(t_ms);
                                    worker.send(WorkerCmd::Pause);
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::TogglePlayPause => {
                                // `ui.handle_event` already updated `ui.playback.is_playing`.
                                tv_log::log_line(
                                    "ACTION",
                                    &format!(
                                        "TogglePlayPause is_playing={} native_connected={}",
                                        ui.playback.is_playing, native_connected
                                    ),
                                );
                                last_playback_poll_ms = t_ms;
                                last_polled_progress_ms = ui.playback.progress_ms;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        if ui.playback.is_playing {
                                            np.send(NativeCmd::Resume);
                                        } else {
                                            np.send(NativeCmd::Pause);
                                        }
                                    }
                                } else if ui.playback.is_playing {
                                    let _ = audio.play(t_ms);
                                    worker.send(WorkerCmd::Resume);
                                } else {
                                    let _ = audio.pause(t_ms);
                                    worker.send(WorkerCmd::Pause);
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::NextTrack => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!("NextTrack native_connected={}", native_connected),
                                );
                                let had_manual_queue = !queue.playing_next.is_empty();
                                let outcome = queue.skip_next();
                                if let SkipOutcome::Play(ref next) = outcome {
                                    ui.playback.track = Some(next.clone());
                                    ui.sync_progress(0, true);
                                    let _ = audio.load_track(&next.uri, next.duration_ms, t_ms);
                                }
                                sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        if spirc_queue_dirty
                                            || had_manual_queue
                                            || queue.total_upcoming() > 0
                                            || matches!(outcome, SkipOutcome::Play(_))
                                        {
                                            if !dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                np.send(NativeCmd::Next);
                                            }
                                        } else {
                                            np.send(NativeCmd::Next);
                                        }
                                    }
                                } else {
                                    worker.send(WorkerCmd::NextTrack);
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::PrevTrack => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!(
                                        "PrevTrack progress_ms={} native_connected={}",
                                        ui.playback.progress_ms, native_connected
                                    ),
                                );
                                // Standard Spotify behavior: >3s into a track rewinds to 0 without
                                // popping queue history; <=3s jumps to previous track (or seeks 0 if none).
                                if ui.playback.progress_ms > 3_000 {
                                    ui.sync_progress(0, true);
                                    last_playback_poll_ms = t_ms;
                                    last_polled_progress_ms = 0;
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            np.send(NativeCmd::SeekMs(0));
                                        }
                                    } else {
                                        let _ = audio.seek_ms(0, t_ms);
                                        worker.send(WorkerCmd::SeekMs(0));
                                    }
                                } else if let Some(prev) = queue.skip_previous() {
                                    ui.playback.track = Some(prev.clone());
                                    ui.sync_progress(0, true);
                                    last_playback_poll_ms = t_ms;
                                    last_polled_progress_ms = 0;
                                    let _ = audio.load_track(&prev.uri, prev.duration_ms, t_ms);
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if !dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                np.send(NativeCmd::Prev);
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PrevTrack);
                                    }
                                } else {
                                    ui.sync_progress(0, true);
                                    last_playback_poll_ms = t_ms;
                                    last_polled_progress_ms = 0;
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            np.send(NativeCmd::SeekMs(0));
                                        }
                                    } else {
                                        let _ = audio.seek_ms(0, t_ms);
                                        worker.send(WorkerCmd::PrevTrack);
                                    }
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::SeekRelativeMs(delta) => {
                                let cur = ui.playback.progress_ms as i64 + delta as i64;
                                let dur = ui
                                    .playback
                                    .track
                                    .as_ref()
                                    .map(|t| t.duration_ms)
                                    .unwrap_or(0) as i64;
                                let target = cur.clamp(0, dur.max(0)) as u32;
                                tv_log::log_line(
                                    "ACTION",
                                    &format!(
                                        "SeekRelativeMs delta={} target_ms={} native_connected={}",
                                        delta, target, native_connected
                                    ),
                                );
                                ui.sync_progress(target, true);
                                last_playback_poll_ms = t_ms;
                                last_polled_progress_ms = target;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::SeekMs(target));
                                    }
                                } else {
                                    let _ = audio.seek_ms(target, t_ms);
                                    worker.send(WorkerCmd::SeekMs(target));
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::SeekMs(target) => {
                                let dur = ui
                                    .playback
                                    .track
                                    .as_ref()
                                    .map(|t| t.duration_ms)
                                    .unwrap_or(u32::MAX);
                                let clamped = target.min(dur);
                                ui.sync_progress(clamped, true);
                                last_playback_poll_ms = t_ms;
                                last_polled_progress_ms = clamped;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::SeekMs(clamped));
                                    }
                                } else {
                                    let _ = audio.seek_ms(clamped, t_ms);
                                    worker.send(WorkerCmd::SeekMs(clamped));
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::CycleCrossfade => {
                                let next = match ui.crossfade_secs {
                                    0 => 2,
                                    1..=2 => 4,
                                    3..=4 => 6,
                                    5..=6 => 8,
                                    7..=8 => 12,
                                    _ => 0,
                                };
                                ui.crossfade_secs = next;
                                config.crossfade_secs = next;
                                if let Some(ref np) = native_player {
                                    np.send(NativeCmd::SetCrossfade(next));
                                }
                                worker.send(WorkerCmd::SaveConfig {
                                    path: config_path.clone(),
                                    config: Box::new(config.clone()),
                                });
                            }
                            UiAction::ToggleShuffle => {
                                // `ui.handle_event` already toggled `ui.playback.shuffle`.
                                let next_shuffle = ui.playback.shuffle;
                                queue.set_shuffle(next_shuffle);
                                sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    // Keep current track playing uninterrupted; defer syncing the
                                    // reordered SmartQueue to spirc until next skip or EndOfTrack.
                                    spirc_queue_dirty = true;
                                } else {
                                    worker.send(WorkerCmd::SetShuffle(next_shuffle));
                                    worker.send(WorkerCmd::FetchQueue);
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::CycleRepeat => {
                                // `ui.handle_event` already cycled `ui.playback.repeat`.
                                let next_repeat = ui.playback.repeat;
                                queue.set_repeat(next_repeat);
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    // Keep spirc at RepeatMode::Off so SmartQueue handles
                                    // RepeatMode::Track and full-list RepeatMode::Context via EndOfTrack.
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::SetRepeat(RepeatMode::Off));
                                    }
                                } else {
                                    worker.send(WorkerCmd::SetRepeat(next_repeat));
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::ToggleLike => {
                                // `ui.handle_event` already toggled `tr.liked`.
                                if let Some(tr) = ui.playback.track.clone() {
                                    if tr.liked {
                                        liked_track_ids.insert(tr.id.clone());
                                        if !ui.liked_tracks.iter().any(|lt| lt.id == tr.id) {
                                            ui.liked_tracks.insert(0, tr.clone());
                                        }
                                    } else {
                                        liked_track_ids.remove(&tr.id);
                                        ui.liked_tracks.retain(|lt| lt.id != tr.id);
                                    }
                                    sync_liked_tracks_ui_views(&mut ui);
                                    worker.send(WorkerCmd::ToggleLike {
                                        track_id: tr.id.clone(),
                                        liked: tr.liked,
                                        track: Some(tr),
                                    });
                                }
                            }
                            UiAction::PlayUri(uri) => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!(
                                        "PlayUri uri={} native_connected={}",
                                        uri, native_connected
                                    ),
                                );
                                pending_autoplay_radio = false;
                                let s = spotirust_core::i18n::strings(config.language);
                                let in_liked = uri == "spotify:collection:tracks"
                                    || (ui.screen == ScreenId::CollectionDetail
                                        && ui.collection_detail.uri == "spotify:collection:tracks")
                                    || (ui.screen == ScreenId::Library
                                        && ui.library_tab == spotirust_ui::LibraryTab::LikedSongs);

                                // Record accurate PLAYING FROM context
                                let ctx_opt = if in_liked {
                                    Some(spotirust_core::models::PlaybackContext {
                                        uri: "spotify:collection:tracks".into(),
                                        title: s.library_liked_songs.into(),
                                        kind: ContentKind::LikedSongs,
                                    })
                                } else if ui.screen == ScreenId::CollectionDetail
                                    && !ui.collection_detail.title.is_empty()
                                {
                                    Some(spotirust_core::models::PlaybackContext {
                                        uri: ui.collection_detail.uri.clone(),
                                        title: ui.collection_detail.title.clone(),
                                        kind: ui.collection_detail.kind,
                                    })
                                } else if ui.screen == ScreenId::Radio {
                                    Some(spotirust_core::models::PlaybackContext {
                                        uri: uri.clone(),
                                        title: if ui.radio.title.is_empty() {
                                            s.nav_radio.into()
                                        } else {
                                            ui.radio.title.clone()
                                        },
                                        kind: ContentKind::Playlist,
                                    })
                                } else if ui.screen == ScreenId::Search {
                                    Some(spotirust_core::models::PlaybackContext {
                                        uri: uri.clone(),
                                        title: s.nav_search.into(),
                                        kind: ContentKind::Track,
                                    })
                                } else {
                                    None
                                };
                                if let Some(ref ctx) = ctx_opt {
                                    ui.playback.context = Some(ctx.clone());
                                }

                                // Seed SmartQueue (single source of truth) from all currently known tracks
                                let context_tracks = if in_liked {
                                    collect_collection_tracks(
                                        &ui,
                                        "spotify:collection:tracks",
                                        false,
                                        0,
                                    )
                                } else if ui.screen == ScreenId::CollectionDetail
                                    && !ui.collection_detail.tracks.is_empty()
                                {
                                    collect_collection_tracks(
                                        &ui,
                                        &ui.collection_detail.uri,
                                        false,
                                        0,
                                    )
                                } else if ui.screen == ScreenId::Radio && !ui.radio.tracks.is_empty()
                                {
                                    ui.radio
                                        .tracks
                                        .iter()
                                        .filter(|tr| {
                                            tr.is_playable && tr.uri.starts_with("spotify:track:")
                                        })
                                        .cloned()
                                        .collect()
                                } else {
                                    Vec::new()
                                };

                                if !context_tracks.is_empty() {
                                    pending_play_collection = None;
                                    let start_idx = if uri.starts_with("spotify:track:") {
                                        context_tracks
                                            .iter()
                                            .position(|t| t.uri == uri)
                                            .unwrap_or(0)
                                    } else if ui.playback.shuffle {
                                        queue.pick_random_index(context_tracks.len(), t_ms)
                                    } else {
                                        0
                                    };
                                    queue.shuffle = ui.playback.shuffle;
                                    let ctx = ctx_opt.unwrap_or(spotirust_core::models::PlaybackContext {
                                        uri: uri.clone(),
                                        title: String::new(),
                                        kind: ContentKind::Playlist,
                                    });
                                    let paginate_uri = ctx.uri.clone();
                                    if let Some(chosen) =
                                        queue.start_context(ctx, context_tracks, start_idx)
                                    {
                                        ui.playback.track = Some(chosen);
                                        ui.sync_progress(0, true);
                                    }
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                ui.playback.is_playing = true;
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUris(
                                            queue.playback_uris_from_current(200),
                                        ));
                                    }
                                    // Trigger non-blocking background pagination if more tracks exist
                                    // and this URI is not already being paginated.
                                    let needs_more_pages = (in_liked
                                        && !liked_songs_fully_paginated)
                                        || (ui.screen == ScreenId::CollectionDetail
                                            && ui.collection_detail.uri == paginate_uri
                                            && ui.collection_total
                                                > ui.collection_detail.tracks.len());
                                    if needs_more_pages
                                        && active_pagination_uri.as_deref()
                                            != Some(paginate_uri.as_str())
                                    {
                                        let req_gen = worker.next_collection_gen();
                                        active_pagination_uri = Some(paginate_uri.clone());
                                        dispatch_collection_fetch(
                                            paginate_uri,
                                            req_gen,
                                            native_connected,
                                            &native_player,
                                            &worker,
                                        );
                                    }
                                } else if uri == "spotify:collection:tracks"
                                    || uri.starts_with("spotify:playlist:")
                                    || uri.starts_with("spotify:album:")
                                {
                                    // Unloaded playlist/album/Liked Songs: paginate non-blockingly and
                                    // start playback via SmartQueue as soon as page 1 arrives.
                                    pending_play_collection =
                                        Some((uri.clone(), ui.playback.shuffle));
                                    if active_pagination_uri.as_deref() != Some(uri.as_str()) {
                                        let req_gen = worker.next_collection_gen();
                                        active_pagination_uri = Some(uri.clone());
                                        dispatch_collection_fetch(
                                            uri,
                                            req_gen,
                                            native_connected,
                                            &native_player,
                                            &worker,
                                        );
                                    }
                                } else if uri.starts_with("spotify:track:") {
                                    // Standalone track (Search/Home): start a clean single-track context
                                    // so stale `next_up` from a previous playlist is cleared.
                                    let tr = find_track_by_uri(&ui, &uri);
                                    let single_ctx = ctx_opt.unwrap_or(
                                        spotirust_core::models::PlaybackContext {
                                            uri: uri.clone(),
                                            title: tr.name.clone(),
                                            kind: ContentKind::Track,
                                        },
                                    );
                                    if let Some(chosen) =
                                        queue.start_context(single_ctx, vec![tr], 0)
                                    {
                                        ui.playback.track = Some(chosen);
                                        ui.sync_progress(0, true);
                                    }
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                ui.playback.is_playing = true;
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUri(uri));
                                    }
                                } else {
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            np.send(NativeCmd::PlayUri(uri));
                                            expected_spirc_track_id = None;
                                            spirc_loaded_remaining = 0;
                                            spirc_queue_dirty = false;
                                            ui.playback.is_playing = true;
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUri(uri));
                                    }
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::QueueUri(uri) => {
                                // NEVER interrupt the currently playing track: append to SmartQueue's
                                // manual FIFO `playing_next` tier and update UI immediately.
                                let tr = find_track_by_uri(&ui, &uri);
                                queue.add_to_queue(tr, t_ms);
                                sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    spirc_queue_dirty = true;
                                } else {
                                    worker.send(WorkerCmd::QueueUri(uri));
                                }
                                scheduler.on_user_command(frame_start);
                            }
                            UiAction::StartRadio(uri) => {
                                pending_autoplay_radio = false;
                                ui.navigate(ScreenId::Radio);
                                let seed_track = if let Some(artist_id) = uri.strip_prefix("spotify:artist:") {
                                    let (artist_name, artist_img) = if ui.artist_detail.artist_id == artist_id {
                                        let name = ui.artist_detail.page.artist.name.clone();
                                        let img = ui
                                            .artist_detail
                                            .page
                                            .artist
                                            .best_image_url()
                                            .map(|s| s.to_string())
                                            .unwrap_or_default();
                                        (name, img)
                                    } else {
                                        (String::new(), String::new())
                                    };
                                    let mut album = AlbumSummary::default();
                                    if !artist_img.is_empty() {
                                        album.images.push(ImageRef {
                                            url: artist_img,
                                            width: 300,
                                            height: 300,
                                        });
                                    }
                                    Some(Track {
                                        id: artist_id.to_string(),
                                        uri: uri.clone(),
                                        name: artist_name.clone(),
                                        artists: vec![ArtistSummary {
                                            id: artist_id.to_string(),
                                            name: artist_name,
                                            uri: uri.clone(),
                                        }],
                                        album,
                                        is_playable: true,
                                        ..Track::default()
                                    })
                                } else if !uri.is_empty() {
                                    Some(find_track_by_uri(&ui, &uri))
                                } else {
                                    ui.playback.track.clone()
                                };
                                let effective_seed = seed_track
                                    .as_ref()
                                    .map(|t| t.uri.clone())
                                    .unwrap_or_else(|| uri.clone());
                                if effective_seed != last_radio_seed || ui.radio.tracks.is_empty() {
                                    last_radio_seed = effective_seed;
                                    radio_fetch_sent_this_batch = true;
                                    ui.radio.tracks.clear();
                                    if native_connected
                                        && (uri.starts_with("spotify:artist:")
                                            || uri.starts_with("spotify:track:"))
                                    {
                                        if let Some(ref np) = native_player {
                                            np.send(NativeCmd::SessionFetchRadio(uri));
                                        } else {
                                            worker.send(WorkerCmd::FetchRadio {
                                                seed_uri: uri,
                                                fallback_track: seed_track,
                                            });
                                        }
                                    } else {
                                        worker.send(WorkerCmd::FetchRadio {
                                            seed_uri: uri,
                                            fallback_track: seed_track,
                                        });
                                    }
                                }
                            }
                            UiAction::TransferDevice(dev_id) => {
                                let is_tv = native_device_id.as_deref() == Some(dev_id.as_str())
                                    || ui
                                        .devices
                                        .iter()
                                        .any(|d| d.id == dev_id && d.is_local_tv);
                                if is_tv && native_connected {
                                    let was_remote_playing = ui.playback.is_playing
                                        && ui
                                            .playback
                                            .device
                                            .as_ref()
                                            .map(|d| !d.is_local_tv)
                                            .unwrap_or(false);
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::Activate);
                                    }
                                    let mut chosen_tv = None;
                                    for d in &mut ui.devices {
                                        d.is_active = d.is_local_tv || d.id == dev_id;
                                        if d.is_active && d.is_local_tv {
                                            chosen_tv = Some(d.clone());
                                        }
                                    }
                                    if let Some(tv_dev) = chosen_tv {
                                        ui.playback.device = Some(tv_dev);
                                    }
                                    if was_remote_playing {
                                        worker.send(WorkerCmd::TransferDevice(dev_id));
                                    }
                                    ui.set_status("LG TV Audio active", t_ms, 2_500);
                                } else {
                                    worker.send(WorkerCmd::TransferDevice(dev_id));
                                }
                                scheduler.on_device_switch(frame_start);
                            }
                            UiAction::VolumeDelta(delta) => {
                                let new_vol = (ui.playback.volume_percent as i16 + delta as i16)
                                    .clamp(0, 100) as u8;
                                muted = new_vol == 0;
                                if new_vol > 0 {
                                    pre_mute_volume = new_vol;
                                    config.last_volume = new_vol;
                                }
                                ui.playback.volume_percent = new_vol;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::SetVolume(new_vol));
                                    }
                                } else {
                                    let _ = audio.set_volume(new_vol as f32);
                                    worker.send(WorkerCmd::SetVolume(new_vol));
                                }
                            }
                            UiAction::ToggleMute => {
                                muted = !muted;
                                let target_vol = if muted {
                                    if ui.playback.volume_percent > 0 {
                                        pre_mute_volume = ui.playback.volume_percent;
                                    }
                                    0
                                } else {
                                    pre_mute_volume.max(10)
                                };
                                ui.playback.volume_percent = target_vol;
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        np.send(NativeCmd::SetVolume(target_vol));
                                    }
                                } else {
                                    let _ = audio.set_volume(target_vol as f32);
                                    worker.send(WorkerCmd::SetVolume(target_vol));
                                }
                            }
                            UiAction::EndJam => {
                                if let Ok(mut jm) = jam_mgr.lock() {
                                    jm.end_jam();
                                }
                                ui.jam.active = false;
                            }
                            UiAction::ToggleJamGuests => {
                                // Already toggled by `UiState::activate_focused`.
                            }
                            UiAction::SearchQueryChanged {
                                query,
                                generation: _,
                            } => {
                                let ticket = ui.search_gen.current();
                                let is_immediate = query.is_empty()
                                    || pending_search
                                        .as_ref()
                                        .map(|(prev_q, _, _)| prev_q == &query)
                                        .unwrap_or(false);
                                if is_immediate {
                                    pending_search = None;
                                    worker.send(WorkerCmd::Search { query, ticket });
                                } else {
                                    pending_search = Some((
                                        query,
                                        ticket,
                                        frame_start + Duration::from_millis(SEARCH_DEBOUNCE_MS),
                                    ));
                                }
                            }
                            UiAction::RefreshPairing => {
                                let old_srv = pairing_server.take();
                                pairing_rx = None;
                                let initial_cid = if config.client_id.is_empty() {
                                    None
                                } else {
                                    Some(config.client_id.clone())
                                };
                                ui.client_id_status = "Refreshing pairing QR...".into();
                                let (tx, rx) = mpsc::channel();
                                pairing_restart_rx = Some(rx);
                                let _ = thread::Builder::new()
                                    .name("pairing-restart".into())
                                    .spawn(move || {
                                        if let Some(mut srv) = old_srv {
                                            srv.stop();
                                        }
                                        let res = TvPairingServer::start(
                                            8989,
                                            initial_cid.as_deref(),
                                        )
                                        .map(|(srv, prx)| {
                                            srv.set_log_provider(Arc::new(tv_log::recent_lines));
                                            srv.set_waker(Arc::new(spotirust_webos::wake_event_loop));
                                            (srv, prx)
                                        })
                                        .map_err(|e| e.to_string());
                                        let _ = tx.send(res);
                                        spotirust_webos::wake_event_loop();
                                    });
                            }
                            UiAction::ToggleLanguage => {
                                config.language = match config.language {
                                    Lang::En => Lang::Ru,
                                    Lang::Ru => Lang::En,
                                };
                                ui.ui_lang = config.language;
                                worker.send(WorkerCmd::SaveConfig {
                                    path: config_path.clone(),
                                    config: Box::new(config.clone()),
                                });
                                let msg = match config.language {
                                    Lang::Ru => "Язык интерфейса: Русский",
                                    Lang::En => "Interface language: English",
                                };
                                ui.set_status(msg, t_ms, 3_000);
                            }
                            UiAction::Logout => {
                                tv_log::log_line("ACTION", "Logout");
                                active_pagination_uri = None;
                                tokens.sign_out();
                                config.access_token = None;
                                config.refresh_token = None;
                                config.token_expires_epoch = 0;
                                config.oauth_scope = None;
                                worker.send(WorkerCmd::SaveConfig {
                                    path: config_path.clone(),
                                    config: Box::new(config.clone()),
                                });
                                if let Some(np) = native_player.take() {
                                    np.send(NativeCmd::Shutdown);
                                }
                                worker.send(WorkerCmd::DeleteFiles(vec![
                                    config_dir.join("credentials.json"),
                                    config_dir.join(crate::native_player::LIBRESPOT_AUTH_CACHE_FILE),
                                ]));
                                native_connected = false;
                                native_device_id = None;
                                ui.connection_status = "Signed out".into();
                                ui.screen = ScreenId::Login;
                                ui.focus = UiState::default_focus_for(ScreenId::Login);
                                if let Some(ref srv) = pairing_server {
                                    ui.login_pairing_url = srv.pairing_url(&lan_ip);
                                    ui.login_auth_url = ui.login_pairing_url.clone();
                                } else {
                                    let initial_cid = if config.client_id.is_empty() {
                                        None
                                    } else {
                                        Some(config.client_id.as_str())
                                    };
                                    if let Ok((srv, rx)) = TvPairingServer::start(8989, initial_cid) {
                                        srv.set_log_provider(Arc::new(tv_log::recent_lines));
                                        srv.set_waker(Arc::new(spotirust_webos::wake_event_loop));
                                        ui.login_pairing_url = srv.pairing_url(&lan_ip);
                                        ui.login_auth_url = ui.login_pairing_url.clone();
                                        pairing_server = Some(srv);
                                        pairing_rx = Some(rx);
                                    }
                                }
                                ui.set_status("Signed out of Spotify", t_ms, 4_000);
                            }
                            UiAction::JumpToQueueIndex(idx) => {
                                tv_log::log_line(
                                    "ACTION",
                                    &format!(
                                        "JumpToQueueIndex idx={} native_connected={}",
                                        idx, native_connected
                                    ),
                                );
                                if let Some(track) = queue.skip_to_queue_index(idx) {
                                    ui.playback.track = Some(track.clone());
                                    ui.sync_progress(0, true);
                                    last_playback_poll_ms = t_ms;
                                    last_polled_progress_ms = 0;
                                    let _ = audio.load_track(&track.uri, track.duration_ms, t_ms);
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                ui.playback.is_playing = true;
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUris(
                                            queue.playback_uris_from_current(200),
                                        ));
                                    }
                                    scheduler.on_user_command(frame_start);
                                }
                            }
                        }
                    }
                    // Auto-start non-blocking Liked Songs pagination whenever the user lands on
                    // Library -> Liked Songs (via navigation or tab switch) and full list isn't loaded.
                    if ui.screen == ScreenId::Library
                        && ui.library_tab == spotirust_ui::LibraryTab::LikedSongs
                        && !liked_songs_fully_paginated
                        && active_pagination_uri.as_deref() != Some("spotify:collection:tracks")
                    {
                        let req_gen = worker.next_collection_gen();
                        active_pagination_uri = Some("spotify:collection:tracks".to_string());
                        dispatch_collection_fetch(
                            "spotify:collection:tracks".to_string(),
                            req_gen,
                            native_connected,
                            &native_player,
                            &worker,
                        );
                    }
                }
            }
        }
        if !running.load(Ordering::Acquire) {
            break;
        }

        // 2. Audio tick & events
        for aev in audio.tick(t_ms) {
            if matches!(aev, AudioEvent::TrackEnded) {
                if let SkipOutcome::Play(next) = queue.on_track_ended() {
                    ui.playback.track = Some(next.clone());
                    let _ = audio.load_track(&next.uri, next.duration_ms, t_ms);
                    dirty = true;
                }
            }
        }
        if ui.playback.is_playing && ui.playback.track.is_some() {
            let is_local_tv = ui
                .playback
                .device
                .as_ref()
                .map(|d| d.is_local_tv)
                .unwrap_or(false);
            if is_local_tv && audio.interpolated_position_ms(t_ms) > 0 {
                ui.playback.progress_ms = audio.interpolated_position_ms(t_ms);
            } else {
                let dur = ui
                    .playback
                    .track
                    .as_ref()
                    .map(|t| t.duration_ms)
                    .unwrap_or(0);
                ui.playback.progress_ms = interpolate_remote_progress(
                    last_polled_progress_ms,
                    last_playback_poll_ms,
                    t_ms,
                    dur,
                );
            }
            // Only dirty rail screens (which draw the Top-Right Now-Playing Pill equalizer/bar)
            // at 4 Hz; NowPlaying/Lyrics are driven smoothly by `tick_changed`, and Login has no bar.
            if ui.screen.has_left_rail() {
                let bucket = ui.playback.progress_ms / 250;
                if bucket != last_progress_bucket {
                    last_progress_bucket = bucket;
                    dirty = true;
                }
            }
        }

        // 3. Request lyrics + artwork only when active track/cover changes (never per-frame)
        if let Some(ref tr) = ui.playback.track {
            if let Some(cover) = tr.album.best_image_url() {
                let cover_tid = spotirust_ui::render::artwork_texture_id(cover);
                if cover_tid != last_cover_tid {
                    last_cover_tid = cover_tid;
                    register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, cover);
                    if let Some(&pal) = palette_cache.get(&cover_tid) {
                        ui.now_playing_palette = Some(pal);
                        ui.now_playing_accent = Some(pal.0);
                    } else {
                        ui.now_playing_palette = None;
                        ui.now_playing_accent = accent_cache.get(&cover_tid).copied();
                    }
                }
            }
            if tr.id != last_lyric_track_id {
                last_lyric_track_id = tr.id.clone();
                let artist_name = tr
                    .artists
                    .first()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                worker.send(WorkerCmd::FetchLyrics(LyricsQuery {
                    track_id: tr.id.clone(),
                    artist: artist_name,
                    title: tr.name.clone(),
                    album: tr.album.name.clone(),
                    duration_ms: tr.duration_ms,
                }));
            }
        }

        // 4. Drain pairing / zeroconf / worker / decoded images
        if let Some(ref rx) = pairing_rx {
            if let Ok(res) = rx.try_recv() {
                match res.kind {
                    PairingGrantKind::WebApi => {
                        config.client_id = res.client_id.clone();
                        worker.send(WorkerCmd::ExchangePairing {
                            client_id: res.client_id,
                            code: res.code,
                            redirect_uri: res.redirect_uri,
                            code_verifier: res.code_verifier,
                        });
                    }
                    PairingGrantKind::Playback => {
                        tv_log::log_line(
                            "NATIVE",
                            "Received Playback OAuth callback; exchanging authorization code",
                        );
                        worker.send(WorkerCmd::ExchangePlaybackCode {
                            client_id: res.client_id,
                            code: res.code,
                            code_verifier: res.code_verifier,
                            redirect_uri: res.redirect_uri,
                        });
                    }
                }
            }
        }
        if !backgrounded && t_ms.saturating_sub(last_mdns_poll_ms) >= MDNS_POLL_INTERVAL_MS {
            let _ = mdns.poll_once();
            last_mdns_poll_ms = t_ms;
        }
        if t_ms.saturating_sub(last_mdns_announce_ms) >= 60_000 {
            let _ = mdns.announce_once();
            last_mdns_announce_ms = t_ms;
        }
        if let Some(ref zc) = zeroconf {
            for zev in zc.take_events() {
                dirty = true;
                match zev {
                    ConnectEvent::UserAdded(user) => {
                        tv_log::log_line(
                            "CONNECT",
                            &format!("Zeroconf UserAdded username={}", user.username),
                        );
                        if !user.credential.auth_data.is_empty() {
                            worker.send(WorkerCmd::SaveCachedBlob {
                                config_dir: config_dir.clone(),
                                username: user.username.clone(),
                                blob: user.credential.auth_data.clone(),
                            });
                            if let Some(ref np) = native_player {
                                np.send(NativeCmd::AuthenticateBlob {
                                    username: user.username.clone(),
                                    blob: user.credential.auth_data.clone(),
                                });
                            } else if NativePlayerHandle::is_supported() {
                                tv_log::log_line(
                                    "CONNECT",
                                    &format!(
                                        "Starting NativePlayerHandle from Zeroconf blob for '{}'",
                                        user.username
                                    ),
                                );
                                let handle = NativePlayerHandle::start_with_config_dir(
                                    String::new(),
                                    config.device_name.clone(),
                                    zc_device_id.clone(),
                                    Some(config_dir.clone()),
                                );
                                handle.send(NativeCmd::AuthenticateBlob {
                                    username: user.username.clone(),
                                    blob: user.credential.auth_data.clone(),
                                });
                                native_player = Some(handle);
                            }
                        }
                        ui.client_id_status =
                            format!("Spotify Connect: {} active", user.username);
                        ui.set_status(
                            format!("Connected via Spotify Connect: {}", user.username),
                            t_ms,
                            5_000,
                        );
                        if !ui.devices.iter().any(|d| d.is_local_tv) {
                            ui.devices.insert(
                                0,
                                ConnectDevice {
                                    id: zc_device_id.clone(),
                                    name: if user.device_name.is_empty() {
                                        config.device_name.clone()
                                    } else {
                                        user.device_name.clone()
                                    },
                                    kind: "TV".into(),
                                    is_active: true,
                                    is_restricted: false,
                                    volume_percent: ui.playback.volume_percent,
                                    is_local_tv: true,
                                },
                            );
                        }
                        if !native_connected {
                            worker.send(WorkerCmd::FetchDevices);
                            worker.send(WorkerCmd::PollPlayback);
                        }
                    }
                    ConnectEvent::UsersReset => {
                        for d in &mut ui.devices {
                            if d.is_local_tv {
                                d.is_active = false;
                            }
                        }
                        ui.set_status("Spotify Connect session disconnected", t_ms, 4_000);
                    }
                }
            }
        }
        if let Some(ref np) = native_player {
            while let Some(nev) = np.try_recv() {
                dirty = true;
                match nev {
                    NativeEvent::Connecting => {
                        native_connected = false;
                        ui.connection_status = "Connecting to LG TV Audio...".into();
                        tv_log::log_line("NATIVE", "State -> Connecting");
                    }
                    NativeEvent::Connected {
                        device_id,
                        device_name,
                    } => {
                        native_connected = true;
                        native_device_id = Some(device_id.clone());
                        ui.connection_status = format!("Connected · {}", device_name);
                        tv_log::log_line(
                            "NATIVE",
                            &format!(
                                "State -> Connected device_id={} name={}",
                                device_id, device_name
                            ),
                        );
                        let local_dev = ConnectDevice {
                            id: device_id.clone(),
                            name: device_name.clone(),
                            kind: "TV".into(),
                            is_active: true,
                            is_restricted: false,
                            volume_percent: ui.playback.volume_percent,
                            is_local_tv: true,
                        };
                        ui.devices.retain(|d| {
                            !is_matching_local_tv(d, Some(device_id.as_str()), &device_name)
                        });
                        for d in &mut ui.devices {
                            d.is_active = false;
                        }
                        ui.devices.insert(0, local_dev.clone());
                        ui.playback.device = Some(local_dev);
                        ui.audio_quality_badge.clear();
                        if let Some(ref np) = native_player {
                            if config.crossfade_secs > 0 {
                                np.send(NativeCmd::SetCrossfade(config.crossfade_secs));
                            }
                            if ui.liked_tracks.is_empty() {
                                np.send(NativeCmd::SessionFetchCollection {
                                    uri: "spotify:collection:tracks".to_string(),
                                    req_gen: 0,
                                });
                            }
                        }
                    }
                    NativeEvent::Disconnected(reason) => {
                        native_connected = false;
                        ui.connection_status = "Reconnecting...".into();
                        for d in &mut ui.devices {
                            if d.is_local_tv {
                                d.is_active = false;
                            }
                        }
                        if ui
                            .playback
                            .device
                            .as_ref()
                            .map(|d| d.is_local_tv)
                            .unwrap_or(false)
                        {
                            ui.playback.device = None;
                        }
                        tv_log::log_line(
                            "NATIVE",
                            &format!("State -> Disconnected: {}", reason),
                        );
                        ui.set_status(
                            format!("LG TV Audio disconnected: {}", reason),
                            t_ms,
                            4_500,
                        );
                    }
                    NativeEvent::TrackChanged {
                        track_id,
                        uri,
                        name,
                        artist,
                        album,
                        cover_url,
                        duration_ms,
                    } => {
                        // Drop stale gapless TrackChanged events from an older spirc track list
                        // while waiting for a newly dispatched SmartQueue window to activate.
                        if let Some(ref exp) = expected_spirc_track_id {
                            if !exp.is_empty() && track_id != *exp {
                                continue;
                            }
                            expected_spirc_track_id = None;
                        } else if !spirc_queue_dirty && queue.sync_native_track_changed(&track_id) {
                            spirc_loaded_remaining = spirc_loaded_remaining.saturating_sub(1);
                            if spirc_loaded_remaining <= 1 && !queue.display_tracks(1).is_empty() {
                                spirc_queue_dirty = true;
                            }
                        }

                        if !cover_url.is_empty() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &cover_url);
                        }
                        let images = if cover_url.is_empty() {
                            Vec::new()
                        } else {
                            vec![ImageRef {
                                url: cover_url,
                                width: 320,
                                height: 320,
                            }]
                        };
                        let tr = Track {
                            id: track_id.clone(),
                            uri,
                            name: name.clone(),
                            artists: if artist.is_empty() {
                                Vec::new()
                            } else {
                                vec![ArtistSummary {
                                    id: String::new(),
                                    uri: String::new(),
                                    name: artist.clone(),
                                }]
                            },
                            album: AlbumSummary {
                                id: String::new(),
                                uri: String::new(),
                                name: album.clone(),
                                release_date: String::new(),
                                total_tracks: 0,
                                images,
                                artists: Vec::new(),
                            },
                            duration_ms,
                            explicit: false,
                            is_playable: true,
                            preview_url: None,
                            track_number: 0,
                            liked: liked_track_ids.contains(&track_id)
                                || ui.liked_tracks.iter().any(|lt| lt.id == track_id),
                        };
                        let cover_tid = tr
                            .album
                            .best_image_url()
                            .map(spotirust_ui::render::artwork_texture_id)
                            .unwrap_or(0);
                        if let Some(&pal) = palette_cache.get(&cover_tid) {
                            ui.now_playing_palette = Some(pal);
                            ui.now_playing_accent = Some(pal.0);
                        } else {
                            ui.now_playing_palette = None;
                            ui.now_playing_accent = accent_cache.get(&cover_tid).copied();
                        }
                        ui.playback.track = Some(tr);
                        ui.sync_progress(0, true);
                        last_playback_poll_ms = t_ms;
                        last_polled_progress_ms = 0;
                        if queue.current.is_some() {
                            sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                        }
                        if !track_id.is_empty() {
                            if !liked_songs_fully_paginated {
                                worker.send(WorkerCmd::CheckTrackLiked(track_id.clone()));
                            }
                            if queue.current.is_none() && !native_connected {
                                worker.send(WorkerCmd::FetchQueue);
                            }
                        }
                        if !track_id.is_empty() && track_id != last_lyric_track_id {
                            last_lyric_track_id = track_id.clone();
                            ui.clear_lyrics();
                            worker.send(WorkerCmd::FetchLyrics(LyricsQuery {
                                track_id,
                                artist,
                                title: name,
                                album,
                                duration_ms,
                            }));
                        }
                    }
                    NativeEvent::Playing { position_ms } => {
                        ui.playback.is_playing = true;
                        ui.sync_progress(position_ms, false);
                        last_playback_poll_ms = t_ms;
                        last_polled_progress_ms = position_ms;
                    }
                    NativeEvent::Paused { position_ms } => {
                        ui.playback.is_playing = false;
                        ui.sync_progress(position_ms, true);
                        last_playback_poll_ms = t_ms;
                        last_polled_progress_ms = position_ms;
                    }
                    NativeEvent::Stopped => {
                        ui.playback.is_playing = false;
                    }
                    NativeEvent::EndOfTrack { track_id } => {
                        if should_handle_native_end_of_track(
                            &track_id,
                            expected_spirc_track_id.as_deref(),
                            queue.current.as_ref().map(|t| t.id.as_str()),
                            spirc_queue_dirty,
                            spirc_loaded_remaining,
                            queue.repeat,
                        ) {
                            match queue.on_track_ended() {
                                SkipOutcome::Play(next) => {
                                    ui.playback.track = Some(next);
                                    ui.sync_progress(0, true);
                                    sync_ui_queue_from_smart_queue(
                                        &mut ui,
                                        &queue,
                                        &surface,
                                        &img_pool,
                                        &mut artwork_urls,
                                    );
                                    dispatch_spirc_queue_window(
                                        np,
                                        &queue,
                                        &mut expected_spirc_track_id,
                                        &mut spirc_loaded_remaining,
                                        &mut spirc_queue_dirty,
                                    );
                                }
                                SkipOutcome::ReplayCurrent(cur) => {
                                    ui.playback.track = Some(cur);
                                    ui.sync_progress(0, true);
                                    dispatch_spirc_queue_window(
                                        np,
                                        &queue,
                                        &mut expected_spirc_track_id,
                                        &mut spirc_loaded_remaining,
                                        &mut spirc_queue_dirty,
                                    );
                                }
                                SkipOutcome::NeedAutoplay { seed } => {
                                    spirc_queue_dirty = false;
                                    if let Some(tr) = seed {
                                        pending_autoplay_radio = true;
                                        worker.send(WorkerCmd::FetchRadio {
                                            seed_uri: tr.uri.clone(),
                                            fallback_track: Some(tr),
                                        });
                                    }
                                }
                                SkipOutcome::EndOfQueue => {
                                    spirc_queue_dirty = false;
                                    ui.playback.is_playing = false;
                                }
                            }
                        }
                    }
                    NativeEvent::VolumeChanged(vol) => {
                        ui.playback.volume_percent = vol;
                        if let Some(ref mut dev) = ui.playback.device {
                            dev.volume_percent = vol;
                        }
                    }
                    NativeEvent::SessionArtistPageLoaded(page_box) => {
                        let mut page = *page_box;
                        if let Some(url) = page.artist.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                        for tr in &mut page.top_tracks {
                            if liked_track_ids.contains(&tr.id)
                                || ui.liked_tracks.iter().any(|lt| lt.id == tr.id)
                            {
                                tr.liked = true;
                            }
                            if let Some(url) = tr.album.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        for al in page
                            .albums
                            .iter()
                            .chain(page.singles.iter())
                            .chain(page.appears_on.iter())
                        {
                            if let Some(url) = al.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        for rel in &page.related_artists {
                            if let Some(url) = rel.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        ui.set_artist_page(page);
                    }
                    NativeEvent::SessionArtistPageFallback(artist_id) => {
                        if ui.artist_detail.artist_id == artist_id {
                            worker.send(WorkerCmd::FetchArtistPage(artist_id));
                        }
                    }
                    NativeEvent::SessionCollectionLoaded {
                        uri,
                        req_gen,
                        mut tracks,
                        total,
                    } => {
                        let is_bg_liked = req_gen == 0 && uri == "spotify:collection:tracks";
                        if is_bg_liked || req_gen == worker.current_collection_gen() {
                            for tr in &mut tracks {
                                if uri == "spotify:collection:tracks"
                                    || liked_track_ids.contains(&tr.id)
                                    || ui.liked_tracks.iter().any(|lt| lt.id == tr.id)
                                {
                                    tr.liked = true;
                                }
                                if let Some(url) = tr.album.best_image_url() {
                                    register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                                }
                            }
                            if active_pagination_uri.as_deref() == Some(uri.as_str()) {
                                active_pagination_uri = None;
                            }
                            if uri == "spotify:collection:tracks" {
                                liked_track_ids.clear();
                                for tr in &tracks {
                                    if !tr.id.is_empty() {
                                        liked_track_ids.insert(tr.id.clone());
                                    }
                                }
                                ui.liked_tracks = tracks.clone();
                                liked_songs_fully_paginated = true;
                                sync_liked_tracks_ui_views(&mut ui);
                                if let Some(ref mut cur) = ui.playback.track {
                                    if liked_track_ids.contains(&cur.id) {
                                        cur.liked = true;
                                    }
                                }
                                worker.send(WorkerCmd::SaveCachedLikedTracks(tracks.clone()));
                            }
                            // Fulfill deferred collection play (e.g. Play / Shuffle on unloaded collection).
                            if pending_play_collection.as_ref().map(|(u, _)| u.as_str())
                                == Some(uri.as_str())
                            {
                                let playable: Vec<Track> = tracks
                                    .iter()
                                    .filter(|tr| tr.is_playable && tr.uri.starts_with("spotify:track:"))
                                    .cloned()
                                    .collect();
                                if !playable.is_empty() {
                                    let (_, shuffled) = pending_play_collection.take().unwrap();
                                    let s = spotirust_core::i18n::strings(config.language);
                                    ui.playback.shuffle = shuffled;
                                    queue.shuffle = shuffled;
                                    let ctx_kind = if uri == "spotify:collection:tracks" {
                                        ContentKind::LikedSongs
                                    } else if uri.starts_with("spotify:album:") {
                                        ContentKind::Album
                                    } else if uri.starts_with("spotify:playlist:") {
                                        ContentKind::Playlist
                                    } else {
                                        ui.collection_detail.kind
                                    };
                                    let ctx_title = if uri == "spotify:collection:tracks" {
                                        s.library_liked_songs.to_string()
                                    } else if ui.collection_detail.uri == uri
                                        && !ui.collection_detail.title.is_empty()
                                    {
                                        ui.collection_detail.title.clone()
                                    } else {
                                        String::new()
                                    };
                                    let ctx = spotirust_core::models::PlaybackContext {
                                        uri: uri.clone(),
                                        title: ctx_title.clone(),
                                        kind: ctx_kind,
                                    };
                                    if !ctx_title.is_empty() {
                                        ui.playback.context = Some(ctx.clone());
                                    }
                                    let start_idx = if shuffled {
                                        queue.pick_random_index(playable.len(), t_ms)
                                    } else {
                                        0
                                    };
                                    if let Some(chosen) = queue.start_context(ctx, playable, start_idx) {
                                        ui.playback.track = Some(chosen);
                                        ui.sync_progress(0, true);
                                    }
                                    sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                                    if should_route_to_native_player(
                                        &native_player,
                                        native_connected,
                                        &ui,
                                    ) {
                                        if let Some(ref np) = native_player {
                                            if dispatch_spirc_queue_window(
                                                np,
                                                &queue,
                                                &mut expected_spirc_track_id,
                                                &mut spirc_loaded_remaining,
                                                &mut spirc_queue_dirty,
                                            ) {
                                                ui.playback.is_playing = true;
                                            }
                                        }
                                    } else {
                                        worker.send(WorkerCmd::PlayUris(
                                            queue.playback_uris_from_current(200),
                                        ));
                                    }
                                } else {
                                    pending_play_collection = None;
                                }
                            }
                            if !is_bg_liked || ui.collection_detail.uri == uri {
                                ui.set_collection_tracks(&uri, tracks);
                                if total > ui.collection_detail.tracks.len() {
                                    ui.collection_total = total;
                                }
                            }
                        }
                    }
                    NativeEvent::SessionCollectionFallback { uri, req_gen } => {
                        if req_gen != 0 && req_gen == worker.current_collection_gen() {
                            worker.send(WorkerCmd::FetchCollectionTracks { uri, req_gen });
                        }
                    }
                    NativeEvent::SessionRadioLoaded(radio_box) => {
                        let mut radio = *radio_box;
                        if !radio.image_url.is_empty() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &radio.image_url);
                        }
                        for tr in &mut radio.tracks {
                            if liked_track_ids.contains(&tr.id)
                                || ui.liked_tracks.iter().any(|lt| lt.id == tr.id)
                            {
                                tr.liked = true;
                            }
                            if let Some(url) = tr.album.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        ui.radio = radio;
                    }
                    NativeEvent::SessionRadioFallback(seed_uri) => {
                        let seed_track = if !seed_uri.is_empty() {
                            Some(find_track_by_uri(&ui, &seed_uri))
                        } else {
                            ui.playback.track.clone()
                        };
                        worker.send(WorkerCmd::FetchRadio {
                            seed_uri,
                            fallback_track: seed_track,
                        });
                    }
                    NativeEvent::Error(msg) => {
                        tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                        ui.set_status(msg, t_ms, 4_500);
                    }
                }
            }
        }
        while let Ok(wev) = worker.rx.try_recv() {
            dirty = true;
            match wev {
                WorkerEvent::ProfileLoaded(p) => {
                    ui.set_offline(false);
                    register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &p.avatar_url);
                    ui.user = p;
                }
                WorkerEvent::HomeLoaded(h) => {
                    ui.set_offline(false);
                    if let Some(ref hero) = h.hero {
                        register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &hero.image_url);
                    }
                    for s in &h.shortcuts {
                        register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &s.image_url);
                    }
                    for shelf in &h.shelves {
                        for item in &shelf.items {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &item.image_url);
                        }
                    }
                    ui.home = h;
                }
                WorkerEvent::DevicesLoaded(mut devs) => {
                    let mut found_local = None;
                    for (idx, d) in devs.iter_mut().enumerate() {
                        if is_matching_local_tv(
                            d,
                            native_device_id.as_deref(),
                            &config.device_name,
                        ) {
                            d.is_local_tv = true;
                            if found_local.is_none() {
                                found_local = Some(idx);
                            }
                        }
                    }
                    if let Some(idx) = found_local {
                        let tv = devs.remove(idx);
                        devs.insert(0, tv);
                    } else if native_connected {
                        if let Some(ref nid) = native_device_id {
                            let any_remote_active = devs.iter().any(|d| d.is_active);
                            devs.insert(
                                0,
                                ConnectDevice {
                                    id: nid.clone(),
                                    name: config.device_name.clone(),
                                    kind: "TV".into(),
                                    is_active: !any_remote_active,
                                    is_restricted: false,
                                    volume_percent: ui.playback.volume_percent,
                                    is_local_tv: true,
                                },
                            );
                        }
                    }
                    ui.devices = devs;
                }
                WorkerEvent::LibraryLoaded {
                    liked,
                    playlists,
                    albums,
                    artists,
                    shows,
                    is_cached,
                } => {
                    for tr in &liked {
                        if let Some(url) = tr.album.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for pl in &playlists {
                        if let Some(url) = pl.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for al in &albums {
                        if let Some(url) = al.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for sh in &shows {
                        if let Some(url) = sh.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for tr in &liked {
                        if !tr.id.is_empty() {
                            liked_track_ids.insert(tr.id.clone());
                        }
                    }
                    if !is_cached || !liked.is_empty() || ui.liked_tracks.is_empty() {
                        ui.liked_tracks = liked;
                        ui.clamp_library_focus();
                    }
                    if !is_cached || !playlists.is_empty() || ui.playlists.is_empty() {
                        ui.playlists = playlists;
                    }
                    if !is_cached || !albums.is_empty() || ui.albums.is_empty() {
                        ui.albums = albums;
                    }
                    if !is_cached || !artists.is_empty() || ui.artists.is_empty() {
                        ui.artists = artists;
                    }
                    if !is_cached || !shows.is_empty() || ui.shows.is_empty() {
                        ui.shows = shows;
                    }
                    // Kick off non-blocking Liked Songs pagination if not yet fully loaded
                    // and no pagination for Liked Songs is already in flight.
                    if !is_cached
                        && !liked_songs_fully_paginated
                        && ui.screen != ScreenId::CollectionDetail
                        && active_pagination_uri.as_deref() != Some("spotify:collection:tracks")
                    {
                        let req_gen = worker.next_collection_gen();
                        active_pagination_uri = Some("spotify:collection:tracks".to_string());
                        dispatch_collection_fetch(
                            "spotify:collection:tracks".to_string(),
                            req_gen,
                            native_connected,
                            &native_player,
                            &worker,
                        );
                    }
                }
                WorkerEvent::QueueLoaded { current, next_up } => {
                    if let Some(ref cur) = current {
                        if let Some(url) = cur.album.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for tr in &next_up {
                        if let Some(url) = tr.album.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    // Never overwrite SmartQueue's authoritative UI queue with stale Web API data
                    // while native playback is active.
                    if !(should_route_to_native_player(&native_player, native_connected, &ui)
                        && queue.current.is_some())
                        && !next_up.is_empty()
                    {
                        ui.queue_up_next = next_up;
                    }
                }
                WorkerEvent::CollectionTracksLoaded {
                    uri,
                    req_gen,
                    tracks,
                    total,
                    append,
                    has_more,
                } => {
                    // Drop stale pages from superseded/cancelled collection fetches on the UI thread.
                    if req_gen != worker.current_collection_gen() {
                        continue;
                    }
                    if !has_more && active_pagination_uri.as_deref() == Some(uri.as_str()) {
                        active_pagination_uri = None;
                    }
                    if !append {
                        register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, &ui.collection_detail.image_url);
                        for tr in tracks.iter().take(16) {
                            if let Some(url) = tr.album.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                    }
                    if uri == "spotify:collection:tracks" {
                        for tr in &tracks {
                            if !tr.id.is_empty() {
                                liked_track_ids.insert(tr.id.clone());
                            }
                        }
                        if append {
                            ui.liked_tracks.extend(tracks.iter().cloned());
                        } else {
                            ui.liked_tracks = tracks.clone();
                            ui.clamp_library_focus();
                        }
                        if !has_more {
                            liked_songs_fully_paginated = true;
                        }
                    }

                    // Merge newly paginated tracks (> page 1) directly into the active SmartQueue
                    // so full-list sequential & shuffled playback immediately includes them.
                    if append
                        && !tracks.is_empty()
                        && queue.context.as_ref().map(|c| c.uri.as_str()) == Some(uri.as_str())
                    {
                        let playable_more: Vec<Track> = tracks
                            .iter()
                            .filter(|tr| tr.is_playable && tr.uri.starts_with("spotify:track:"))
                            .cloned()
                            .collect();
                        if queue.extend_context_tracks(playable_more, t_ms) > 0 {
                            sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                            if should_route_to_native_player(
                                &native_player,
                                native_connected,
                                &ui,
                            ) {
                                spirc_queue_dirty = true;
                            }
                        }
                    }

                    // If a collection play was deferred waiting for page 1, start playback immediately.
                    if pending_play_collection.as_ref().map(|(u, _)| u.as_str())
                        == Some(uri.as_str())
                    {
                        let playable: Vec<Track> = tracks
                            .iter()
                            .filter(|tr| tr.is_playable && tr.uri.starts_with("spotify:track:"))
                            .cloned()
                            .collect();
                        if !playable.is_empty() {
                            let (_, shuffled) = pending_play_collection.take().unwrap();
                            let s = spotirust_core::i18n::strings(config.language);
                            ui.playback.shuffle = shuffled;
                            queue.shuffle = shuffled;
                            let ctx_kind = if uri == "spotify:collection:tracks" {
                                ContentKind::LikedSongs
                            } else if uri.starts_with("spotify:album:") {
                                ContentKind::Album
                            } else if uri.starts_with("spotify:playlist:") {
                                ContentKind::Playlist
                            } else {
                                ui.collection_detail.kind
                            };
                            let ctx_title = if uri == "spotify:collection:tracks" {
                                s.library_liked_songs.to_string()
                            } else if ui.collection_detail.uri == uri
                                && !ui.collection_detail.title.is_empty()
                            {
                                ui.collection_detail.title.clone()
                            } else {
                                String::new()
                            };
                            let ctx = spotirust_core::models::PlaybackContext {
                                uri: uri.clone(),
                                title: ctx_title.clone(),
                                kind: ctx_kind,
                            };
                            if !ctx_title.is_empty() {
                                ui.playback.context = Some(ctx.clone());
                            }
                            let start_idx = if shuffled {
                                queue.pick_random_index(playable.len(), t_ms)
                            } else {
                                0
                            };
                            if let Some(chosen) = queue.start_context(ctx, playable, start_idx) {
                                ui.playback.track = Some(chosen);
                                ui.sync_progress(0, true);
                            }
                            sync_ui_queue_from_smart_queue(&mut ui, &queue, &surface, &img_pool, &mut artwork_urls);
                            if should_route_to_native_player(
                                &native_player,
                                native_connected,
                                &ui,
                            ) {
                                if let Some(ref np) = native_player {
                                    if dispatch_spirc_queue_window(
                                        np,
                                        &queue,
                                        &mut expected_spirc_track_id,
                                        &mut spirc_loaded_remaining,
                                        &mut spirc_queue_dirty,
                                    ) {
                                        ui.playback.is_playing = true;
                                    }
                                }
                            } else {
                                worker.send(WorkerCmd::PlayUris(
                                    queue.playback_uris_from_current(200),
                                ));
                            }
                        } else if !has_more {
                            pending_play_collection = None;
                        }
                    }

                    if append {
                        ui.append_collection_tracks(&uri, tracks, total);
                    } else {
                        if ui.collection_detail.uri == uri {
                            ui.collection_total = total;
                        }
                        ui.set_collection_tracks(&uri, tracks);
                    }
                }
                WorkerEvent::CollectionPaginationEnded { uri, req_gen } => {
                    // Release lock-out on non-first-page pagination error without marking
                    // Liked Songs as fully paginated so retries/resumes can succeed.
                    apply_collection_pagination_ended(
                        &uri,
                        req_gen,
                        worker.current_collection_gen(),
                        &mut active_pagination_uri,
                        &mut pending_play_collection,
                    );
                }
                WorkerEvent::RadioLoaded(radio) => {
                    for tr in &radio.tracks {
                        if let Some(url) = tr.album.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    let playable_autoplay: Vec<Track> = if pending_autoplay_radio {
                        radio
                            .tracks
                            .iter()
                            .filter(|tr| tr.is_playable && tr.uri.starts_with("spotify:track:"))
                            .cloned()
                            .collect()
                    } else {
                        Vec::new()
                    };
                    ui.radio = radio;
                    if pending_autoplay_radio {
                        pending_autoplay_radio = false;
                        if queue.append_autoplay_tracks(playable_autoplay) > 0 {
                            if let SkipOutcome::Play(next) = queue.skip_next() {
                                ui.playback.track = Some(next.clone());
                                ui.sync_progress(0, true);
                                let _ = audio.load_track(&next.uri, next.duration_ms, t_ms);
                                sync_ui_queue_from_smart_queue(
                                    &mut ui,
                                    &queue,
                                    &surface,
                                    &img_pool,
                                    &mut artwork_urls,
                                );
                                if should_route_to_native_player(
                                    &native_player,
                                    native_connected,
                                    &ui,
                                ) {
                                    if let Some(ref np) = native_player {
                                        if dispatch_spirc_queue_window(
                                            np,
                                            &queue,
                                            &mut expected_spirc_track_id,
                                            &mut spirc_loaded_remaining,
                                            &mut spirc_queue_dirty,
                                        ) {
                                            ui.playback.is_playing = true;
                                        }
                                    }
                                } else {
                                    worker.send(WorkerCmd::PlayUris(
                                        queue.playback_uris_from_current(200),
                                    ));
                                }
                            }
                        }
                    }
                }
                WorkerEvent::SearchLoaded { ticket, results } => {
                    if ticket == ui.search_gen.current() {
                        for tr in &results.tracks {
                            if let Some(url) = tr.album.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        for al in &results.albums {
                            if let Some(url) = al.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        for pl in &results.playlists {
                            if let Some(url) = pl.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        for sh in &results.shows {
                            if let Some(url) = sh.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        ui.search_results = results;
                        ui.search_pending = false;
                    }
                }
                WorkerEvent::LyricsLoaded { track_id, lyrics } => {
                    let cur_id = ui
                        .playback
                        .track
                        .as_ref()
                        .map(|t| t.id.as_str())
                        .unwrap_or("");
                    if track_id == cur_id {
                        if let Some(lyr) = lyrics {
                            ui.set_lyrics(lyr);
                        } else {
                            ui.clear_lyrics();
                        }
                    }
                }
                WorkerEvent::TrackLikedChecked { track_id, liked } => {
                    if liked {
                        liked_track_ids.insert(track_id.clone());
                    } else {
                        liked_track_ids.remove(&track_id);
                    }
                    if let Some(ref mut tr) = ui.playback.track {
                        if tr.id == track_id {
                            tr.liked = liked;
                        }
                    }
                }
                WorkerEvent::ArtistPageLoaded(mut page) => {
                    tv_log::log_line(
                        "API",
                        &format!(
                            "ArtistPageLoaded id={} name={} tracks={} albums={} singles={} related={}",
                            page.artist.id,
                            page.artist.name,
                            page.top_tracks.len(),
                            page.albums.len(),
                            page.singles.len(),
                            page.related_artists.len()
                        ),
                    );
                    if let Some(url) = page.artist.best_image_url() {
                        register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                    }
                    for tr in &mut page.top_tracks {
                        if liked_track_ids.contains(&tr.id)
                            || ui.liked_tracks.iter().any(|lt| lt.id == tr.id)
                        {
                            tr.liked = true;
                        }
                        if let Some(url) = tr.album.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for al in page
                        .albums
                        .iter()
                        .chain(page.singles.iter())
                        .chain(page.appears_on.iter())
                    {
                        if let Some(url) = al.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    for rel in &page.related_artists {
                        if let Some(url) = rel.best_image_url() {
                            register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                        }
                    }
                    ui.set_artist_page(page);
                }
                WorkerEvent::ArtistFollowToggled {
                    artist_id,
                    following,
                    ok,
                } => {
                    if !ok && ui.artist_detail.artist_id == artist_id {
                        ui.artist_detail.page.is_following = !following;
                    }
                }
                WorkerEvent::PlaylistTrackMutated {
                    playlist_name,
                    added,
                    ok,
                } => {
                    if ok {
                        let s = spotirust_core::i18n::strings(config.language);
                        let msg = if added {
                            if playlist_name.is_empty() {
                                s.menu_add_to_playlist.to_string()
                            } else {
                                format!("{}: {}", s.menu_add_to_playlist, playlist_name)
                            }
                        } else {
                            s.menu_remove_from_playlist.to_string()
                        };
                        ui.set_status(msg, t_ms, 2_800);
                    }
                }
                WorkerEvent::LikeToggled {
                    track_id,
                    liked,
                    track,
                    ok,
                } => {
                    if !ok {
                        let reverted = !liked;
                        if reverted {
                            liked_track_ids.insert(track_id.clone());
                            if !ui.liked_tracks.iter().any(|lt| lt.id == track_id) {
                                let mut restored = track
                                    .or_else(|| {
                                        ui.playback
                                            .track
                                            .as_ref()
                                            .filter(|t| t.id == track_id)
                                            .cloned()
                                    })
                                    .unwrap_or_else(|| {
                                        find_track_by_uri(
                                            &ui,
                                            &format!("spotify:track:{}", track_id),
                                        )
                                    });
                                restored.liked = true;
                                ui.liked_tracks.insert(0, restored);
                            }
                        } else {
                            liked_track_ids.remove(&track_id);
                            ui.liked_tracks.retain(|lt| lt.id != track_id);
                        }
                        sync_liked_tracks_ui_views(&mut ui);
                        if let Some(ref mut tr) = ui.playback.track {
                            if tr.id == track_id {
                                tr.liked = reverted;
                            }
                        }
                        for t in &mut ui.collection_detail.tracks {
                            if t.id == track_id {
                                t.liked = reverted;
                            }
                        }
                        for t in &mut ui.artist_detail.page.top_tracks {
                            if t.id == track_id {
                                t.liked = reverted;
                            }
                        }
                    }
                }
                WorkerEvent::PlaybackPolled(pb) => {
                    poll_in_flight_since = None;
                    ui.set_offline(false);
                    let mut pb = pb;
                    if let Some(ref mut state) = pb {
                        if let Some(ref mut dev) = state.device {
                            if is_matching_local_tv(
                                dev,
                                native_device_id.as_deref(),
                                &config.device_name,
                            ) {
                                dev.is_local_tv = true;
                            }
                        } else if native_connected
                            && ui
                                .playback
                                .device
                                .as_ref()
                                .map(|d| d.is_local_tv)
                                .unwrap_or(false)
                        {
                            state.device = ui.playback.device.clone();
                        }
                    }
                    scheduler.on_poll_completed(frame_start, pb.as_ref());
                    if let Some(state) = pb {
                        if let Some(ref tr) = state.track {
                            if let Some(url) = tr.album.best_image_url() {
                                register_and_enqueue_art(&surface, &img_pool, &mut artwork_urls, url);
                            }
                        }
                        let mut state = state;
                        if state.context.is_none() && ui.playback.context.is_some() {
                            state.context = ui.playback.context.clone();
                        }
                        if let Some(ref mut tr) = state.track {
                            if liked_track_ids.contains(&tr.id)
                                || ui.liked_tracks.iter().any(|lt| lt.id == tr.id)
                            {
                                tr.liked = true;
                            }
                        }
                        if should_route_to_native_player(&native_player, native_connected, &ui)
                            && queue.current.is_some()
                        {
                            state.shuffle = queue.shuffle;
                            state.repeat = queue.repeat;
                        }
                        let polled_ms = state.progress_ms;
                        last_playback_poll_ms = t_ms;
                        last_polled_progress_ms = polled_ms;
                        ui.playback = state;
                        ui.sync_progress(polled_ms, false);
                    }
                }
                WorkerEvent::AuthTokensUpdated(ts) => {
                    ts.apply_to_config(&mut config);
                    worker.send(WorkerCmd::SaveConfig {
                        path: config_path.clone(),
                        config: Box::new(config.clone()),
                    });
                    // Keep pairing_server alive so http://<TV_IP>:8989/ and /logs stay accessible.
                    ui.screen = ScreenId::Home;
                    ui.focus = UiState::default_focus_for(ScreenId::Home);
                    if NativePlayerHandle::is_supported() && native_player.is_none() {
                        tv_log::log_line(
                            "NATIVE",
                            "Launching NativePlayerHandle::start_with_config_dir after login (cache/playback-grant mode)",
                        );
                        ui.connection_status = "Connecting to LG TV Audio...".into();
                        native_player = Some(NativePlayerHandle::start_with_config_dir(
                            String::new(),
                            config.device_name.clone(),
                            zc_device_id.clone(),
                            Some(config_dir.clone()),
                        ));
                    }
                    ui.set_status(spotirust_core::i18n::strings(config.language).status_signed_in, t_ms, 3_000);
                    worker.send(WorkerCmd::FetchHomeAndProfile);
                    worker.send(WorkerCmd::FetchDevices);
                }
                WorkerEvent::PlaybackTokenReady(playback_token) => {
                    tv_log::log_line("NATIVE", "Playback OAuth token acquired");
                    if NativePlayerHandle::is_supported() {
                        if native_player.is_none() {
                            native_player = Some(NativePlayerHandle::start_with_config_dir(
                                String::new(),
                                config.device_name.clone(),
                                zc_device_id.clone(),
                                Some(config_dir.clone()),
                            ));
                        }
                        if let Some(ref np) = native_player {
                            np.send(NativeCmd::AuthenticatePlaybackToken(playback_token));
                        }
                        ui.connection_status = "Connecting to LG TV Audio...".into();
                        // Silent activation — avoid noisy connecting toast
                    }
                }
                WorkerEvent::AuthError(msg) => {
                    ui.client_id_status = msg.clone();
                    ui.set_status(msg, t_ms, 6_000);
                }
                WorkerEvent::ApiError(failure) => {
                    poll_in_flight_since = None;
                    if ui.screen == ScreenId::Login
                        && matches!(failure, ApiFailure::Unauthorized(_))
                    {
                        continue;
                    }
                    let (need_pairing, need_devices) =
                        apply_api_failure(failure, &mut ui, &tokens, t_ms);
                    if need_pairing {
                        if let Some(ref srv) = pairing_server {
                            ui.login_pairing_url = srv.pairing_url(&lan_ip);
                            ui.login_auth_url = ui.login_pairing_url.clone();
                        } else {
                            let initial_cid = if config.client_id.is_empty() {
                                None
                            } else {
                                Some(config.client_id.as_str())
                            };
                            if let Ok((srv, rx)) = TvPairingServer::start(8989, initial_cid) {
                                srv.set_log_provider(Arc::new(tv_log::recent_lines));
                                srv.set_waker(Arc::new(spotirust_webos::wake_event_loop));
                                ui.login_pairing_url = srv.pairing_url(&lan_ip);
                                ui.login_auth_url = ui.login_pairing_url.clone();
                                pairing_server = Some(srv);
                                pairing_rx = Some(rx);
                            }
                        }
                    }
                    if need_devices {
                        worker.send(WorkerCmd::FetchDevices);
                    }
                }
            }
        }
        if let Some(rx) = pairing_restart_rx.as_ref() {
            match rx.try_recv() {
                Ok(Ok((srv, prx))) => {
                    ui.login_pairing_url = srv.pairing_url(&lan_ip);
                    ui.login_auth_url = ui.login_pairing_url.clone();
                    ui.client_id_status = "Pairing QR refreshed (PKCE Ready)".into();
                    pairing_server = Some(srv);
                    pairing_rx = Some(prx);
                    pairing_restart_rx = None;
                    dirty = true;
                }
                Ok(Err(e)) => {
                    ui.client_id_status = format!("Pairing server error: {}", e);
                    pairing_restart_rx = None;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    pairing_restart_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((_, _, due)) = pending_search {
            if frame_start >= due {
                if let Some((query, ticket, _)) = pending_search.take() {
                    worker.send(WorkerCmd::Search { query, ticket });
                }
            }
        }
        tv_log::set_phase(tv_log::PHASE_TEXTURE_UPLOAD);
        let mut frame_uploads = 0usize;
        if img_pool.has_pending_work() {
            while frame_uploads < MAX_TEXTURE_UPLOADS_PER_FRAME {
                let (tid, img) = match img_pool.try_recv_decoded() {
                    Some(pair) => pair,
                    None => break,
                };
                frame_uploads += 1;
                if logged_tex_uploads < 10 {
                    logged_tex_uploads += 1;
                    tv_log::log_line(
                        "ARTWORK",
                        &format!("Uploading texture #{} tid={:#x} {}x{}", logged_tex_uploads, tid, img.width, img.height),
                    );
                }
                let palette = extract_artwork_palette(&img);
                let accent = palette.0;
                if accent_cache.len() >= 128 {
                    accent_cache.clear();
                }
                accent_cache.insert(tid, accent);
                if palette_cache.len() >= 128 {
                    palette_cache.clear();
                }
                palette_cache.insert(tid, palette);
                if let Some(cur_url) = ui
                    .playback
                    .track
                    .as_ref()
                    .and_then(|t| t.album.best_image_url())
                {
                    if spotirust_ui::render::artwork_texture_id(cur_url) == tid {
                        ui.now_playing_palette = Some(palette);
                        ui.now_playing_accent = Some(accent);
                    }
                }
                surface.upload_rgba_texture(tid, &img);
            }
        }
        if frame_uploads > 0 {
            dirty = true;
        }
        tv_log::set_phase(tv_log::PHASE_RENDER_FRAME);

        if ui.clear_expired_status_changed(t_ms) {
            dirty = true;
        }
        let remote_device_active = ui
            .playback
            .device
            .as_ref()
            .map(|d| !d.is_local_tv)
            .unwrap_or(false);
        let poll_ready = poll_in_flight_since
            .map(|since| frame_start.duration_since(since).as_secs() >= 10)
            .unwrap_or(true);
        let need_web_poll = native_player.is_none() || remote_device_active;
        if poll_ready
            && need_web_poll
            && scheduler.should_poll(frame_start)
            && tokens.current_token().is_some()
            && t_ms >= ui.rate_limit_until_ms
        {
            poll_in_flight_since = Some(frame_start);
            worker.send(WorkerCmd::PollPlayback);
        }

        // 5. Advance animations only when active; render on demand when dirty & visible
        let tick_dt = if was_animating
            || (ui.playback.is_playing
                && matches!(ui.screen, ScreenId::NowPlaying | ScreenId::Lyrics))
        {
            dt
        } else {
            1.0 / 60.0
        };
        if ui.tick_changed(tick_dt) {
            dirty = true;
        }
        let animating_now = ui.is_animating();
        was_animating = animating_now;

        if dirty && !backgrounded {
            spotirust_ui::render::build_ui_draw_list_into_with_lang(
                &ui,
                config.language,
                &mut draw_list,
            );
            for cmd in &draw_list.commands {
                match cmd {
                    spotirust_webos::DrawCmd::Text { text, bold, .. } => {
                        dynamic_font.warm_text(text, *bold);
                    }
                    spotirust_webos::DrawCmd::Image { texture_id, .. } => {
                        if !surface.has_texture(*texture_id) {
                            if let Some(url) = artwork_urls.get(texture_id) {
                                img_pool.enqueue(*texture_id, url.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
            if dynamic_font.take_dirty() {
                surface.upload_font_atlas(
                    dynamic_font.width(),
                    dynamic_font.height(),
                    dynamic_font.pixels(),
                );
            }
            let dyn_inv_w = 1.0 / (dynamic_font.width() as f32);
            let dyn_inv_h = 1.0 / (dynamic_font.height() as f32);
            surface.build_batch_with_atlases(
                &draw_list.commands,
                |ch, bold, size| {
                    let g = dynamic_font.lookup_cached(ch, bold)?;
                    let scale = size / BAKED_SIZE;
                    Some(GlyphUv {
                        u0: (g.x as f32) * dyn_inv_w,
                        v0: (g.y as f32) * dyn_inv_h,
                        u1: ((g.x + g.w) as f32) * dyn_inv_w,
                        v1: ((g.y + g.h) as f32) * dyn_inv_h,
                        xoff: (g.xoff as f32) * scale,
                        yoff: (g.yoff as f32) * scale,
                        w: (g.w as f32) * scale,
                        h: (g.h as f32) * scale,
                        advance: ((g.adv_16 as f32) / 16.0) * scale,
                    })
                },
                icon_lookup,
            );
            surface.flush(BG_BASE);
            surface.swap_buffers();
            dirty = false;
            if !logged_first_frame {
                logged_first_frame = true;
                tv_log::log_line(
                    "RENDER",
                    &format!("First frame presented (cmds={})", draw_list.commands.len()),
                );
            }
        }
        tv_log::set_phase(tv_log::PHASE_EVENT_LOOP);

        let frame_elapsed_ms = frame_start.elapsed().as_millis() as u64;
        let search_debounce_remaining_ms = pending_search
            .as_ref()
            .map(|(_, _, due)| due.saturating_duration_since(frame_start).as_millis() as u64);
        let next_poll_ms = if tokens.current_token().is_some() {
            Some(scheduler.time_until_next_poll(frame_start).as_millis() as u64)
        } else {
            None
        };
        let wait_ms = compute_wait_timeout_ms(
            animating_now,
            frame_uploads == MAX_TEXTURE_UPLOADS_PER_FRAME,
            backgrounded,
            ui.playback.is_playing,
            ui.playback.track.is_some(),
            ui.screen,
            ui.playback.progress_ms,
            search_debounce_remaining_ms,
            next_poll_ms,
            ui.status_expires_ms,
            ui.rate_limit_until_ms,
            t_ms,
            frame_elapsed_ms,
        );
        pending_event = surface.wait_event_timeout(wait_ms);
    }

    // Clean shutdown: persist config & queue snapshot, stop background pools & servers
    let _ = config.save(&config_path);
    let _ = queue.save_snapshot(&queue_path);
    if let Some(mut srv) = pairing_server.take() {
        srv.stop();
    }
    if let Some(mut zc) = zeroconf.take() {
        zc.stop();
    }
    if let Some(mut jh) = jam_http.take() {
        jh.stop();
    }
    if let Some(np) = native_player.take() {
        np.send(NativeCmd::Shutdown);
    }
    worker.shutdown();
    img_pool.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_core::http::MockHttpClient;
    use std::time::Duration;

    #[test]
    fn test_self_test_passes() {
        run_self_test().expect("self-test should pass");
    }

    #[test]
    fn test_bench_budget_within_40mb_and_16ms() {
        let report = run_bench_budget().expect("bench budget should pass");
        assert!(report.peak_rss_kb < RSS_BUDGET_KB);
        assert!(report.avg_frame_ms < FRAME_BUDGET_MS);
    }

    #[test]
    fn test_image_decoder_pool_capped_at_4_threads_and_clears_in_flight() {
        let mut pool = ImageDecoderPool::start(None);
        assert_eq!(pool.thread_count(), MAX_IMAGE_DECODERS);
        assert!(pool.enqueue(12345, "http://127.0.0.1:1/missing.jpg".to_string()));
        thread::sleep(Duration::from_millis(50));
        // RAII InFlightGuard must have cleared the failed job so it can be retried later
        assert_eq!(pool.in_flight_count(), 0);
        pool.shutdown();
    }

    #[test]
    fn test_exchange_code_parameter_order_matches_oauth2() {
        let mock = MockHttpClient::new();
        mock.stub(
            "accounts.spotify.com/api/token",
            200,
            Vec::new(),
            br#"{"access_token":"acc","token_type":"Bearer","expires_in":3600,"refresh_token":"ref","scope":"streaming"}"#.to_vec(),
        );
        let ts = exchange_code(
            &mock,
            "my-cid",
            "auth-code-123",
            "http://192.168.1.50:8989/callback",
            "verifier-xyz",
        )
        .expect("exchange_code should succeed");
        assert_eq!(ts.access_token, "acc");
        let reqs = mock.recorded_requests();
        assert_eq!(reqs.len(), 1);
        let body = std::str::from_utf8(reqs[0].body.as_deref().unwrap_or(&[])).unwrap();
        assert!(body.contains("redirect_uri=http%3A%2F%2F192.168.1.50%3A8989%2Fcallback"));
        assert!(body.contains("code_verifier=verifier-xyz"));
        assert!(body.contains("code=auth-code-123"));
    }

    #[test]
    fn test_classify_api_error_and_apply_failure_ux() {
        assert!(matches!(
            classify_api_error(&Error::SignInExpired),
            ApiFailure::Unauthorized(_)
        ));
        assert_eq!(
            classify_api_error(&Error::RateLimited {
                retry_after_secs: 15
            }),
            ApiFailure::RateLimited {
                retry_after_secs: 15
            }
        );
        assert!(matches!(
            classify_api_error(&Error::Network("dns failed".into())),
            ApiFailure::Network(_)
        ));
        assert_eq!(
            classify_api_error(&Error::HttpStatus {
                status: 404,
                body: "{\"error\":{\"reason\":\"NO_ACTIVE_DEVICE\"}}".into()
            }),
            ApiFailure::NoActiveDevice
        );

        let tokens = TokenManager::new(Some(TokenSet {
            client_id: "cid".into(),
            access_token: "acc".into(),
            refresh_token: "ref".into(),
            expires_at_epoch: u64::MAX / 2,
            scope: String::new(),
        }));
        let mut ui = UiState::new();
        ui.screen = ScreenId::Home;

        // Rate limit pauses polling
        let (need_pair, need_dev) = apply_api_failure(
            ApiFailure::RateLimited {
                retry_after_secs: 12,
            },
            &mut ui,
            &tokens,
            1_000,
        );
        assert!(!need_pair && !need_dev);
        assert!(5_000 < ui.rate_limit_until_ms);

        // Network error marks offline
        let _ = apply_api_failure(ApiFailure::Network("timeout".into()), &mut ui, &tokens, 2_000);
        assert!(ui.offline);

        // NoActiveDevice switches to Devices screen and requests device refresh
        let (need_pair, need_dev) =
            apply_api_failure(ApiFailure::NoActiveDevice, &mut ui, &tokens, 3_000);
        assert!(!need_pair && need_dev);
        assert_eq!(ui.screen, ScreenId::Devices);

        // Unauthorized signs out and switches to Login screen
        let (need_pair, need_dev) = apply_api_failure(
            ApiFailure::Unauthorized("expired".into()),
            &mut ui,
            &tokens,
            4_000,
        );
        assert!(need_pair && !need_dev);
        assert_eq!(ui.screen, ScreenId::Login);
        assert!(tokens.current_token().is_none());
    }

    #[test]
    fn test_interpolate_remote_progress_clamps_to_duration() {
        assert_eq!(interpolate_remote_progress(10_000, 1_000, 3_500, 180_000), 12_500);
        assert_eq!(interpolate_remote_progress(178_000, 1_000, 9_000, 180_000), 180_000);
    }

    #[test]
    fn test_should_route_to_native_player_requires_connected_state() {
        let handle = Some(NativePlayerHandle::start_with_config_dir(
            "tok".into(),
            "LG TV".into(),
            "dev-1".into(),
            None,
        ));
        let mut ui = UiState::new();
        // When native_connected is false, MUST NOT route to native player (falls back to Web API)
        assert!(!should_route_to_native_player(&handle, false, &ui));
        // When native_connected is true and no remote device is active, routes to native player
        assert!(should_route_to_native_player(&handle, true, &ui));
        // When a remote (non-TV) device is active, routes to Web API instead
        ui.playback.device = Some(ConnectDevice {
            id: "phone-1".into(),
            name: "Phone".into(),
            kind: "Smartphone".into(),
            is_active: true,
            is_restricted: false,
            volume_percent: 70,
            is_local_tv: false,
        });
        assert!(!should_route_to_native_player(&handle, true, &ui));
        // When local TV device is active and connected, routes to native player
        ui.playback.device = Some(ConnectDevice {
            id: "tv-1".into(),
            name: "LG TV".into(),
            kind: "TV".into(),
            is_active: true,
            is_restricted: false,
            volume_percent: 60,
            is_local_tv: true,
        });
        assert!(should_route_to_native_player(&handle, true, &ui));
    }

    #[test]
    fn test_open_collection_sets_loading_and_populates_tracks() {
        let mut ui = UiState::new();
        ui.open_collection(
            "spotify:playlist:abc123".into(),
            "Night Drive".into(),
            "20 songs".into(),
            "https://img.example/cover.jpg".into(),
            ContentKind::Playlist,
        );
        assert_eq!(ui.screen, ScreenId::CollectionDetail);
        assert!(ui.collection_detail.loading);
        assert!(ui.collection_detail.tracks.is_empty());

        let tr = sample_track("t99", "Synthwave Runner", 215_000);
        ui.set_collection_tracks("spotify:playlist:abc123", vec![tr]);
        assert!(!ui.collection_detail.loading);
        assert_eq!(ui.collection_detail.tracks.len(), 1);
        assert_eq!(ui.collection_detail.tracks[0].name, "Synthwave Runner");
    }

    #[test]
    fn test_pick_best_device_id_and_no_active_device_detection() {
        assert!(is_no_active_device(&Error::HttpStatus {
            status: 404,
            body: "NO_ACTIVE_DEVICE".into(),
        }));
        assert!(!is_no_active_device(&Error::HttpStatus {
            status: 500,
            body: "server error".into(),
        }));

        let devs = vec![
            ConnectDevice {
                id: "restricted-1".into(),
                name: "Locked Speaker".into(),
                kind: "Speaker".into(),
                is_active: true,
                is_restricted: true,
                volume_percent: 50,
                is_local_tv: false,
            },
            ConnectDevice {
                id: "phone-1".into(),
                name: "Phone".into(),
                kind: "Smartphone".into(),
                is_active: false,
                is_restricted: false,
                volume_percent: 70,
                is_local_tv: false,
            },
            ConnectDevice {
                id: "tv-1".into(),
                name: "LG TV".into(),
                kind: "TV".into(),
                is_active: true,
                is_restricted: false,
                volume_percent: 60,
                is_local_tv: true,
            },
        ];
        assert_eq!(pick_best_device_id(&devs).as_deref(), Some("tv-1"));
        assert_eq!(pick_best_device_id(&devs[..2]).as_deref(), Some("phone-1"));
        assert_eq!(pick_best_device_id(&devs[..1]), None);
        assert_eq!(pick_best_device_id(&[]), None);
    }

    #[test]
    fn test_is_matching_local_tv_preserves_native_routing() {
        let tv_by_id = ConnectDevice {
            id: "native-tv-42".into(),
            name: "Other Name".into(),
            kind: "Speaker".into(),
            is_active: true,
            is_restricted: false,
            volume_percent: 80,
            is_local_tv: false,
        };
        assert!(is_matching_local_tv(
            &tv_by_id,
            Some("native-tv-42"),
            "LG webOS TV"
        ));

        let tv_by_name = ConnectDevice {
            id: "webapi-id-99".into(),
            name: "LG webOS TV".into(),
            kind: "TV".into(),
            is_active: true,
            is_restricted: false,
            volume_percent: 80,
            is_local_tv: false,
        };
        assert!(is_matching_local_tv(
            &tv_by_name,
            Some("native-tv-42"),
            "LG webOS TV"
        ));

        let phone = ConnectDevice {
            id: "phone-1".into(),
            name: "Pixel".into(),
            kind: "Smartphone".into(),
            is_active: true,
            is_restricted: false,
            volume_percent: 50,
            is_local_tv: false,
        };
        assert!(!is_matching_local_tv(
            &phone,
            Some("native-tv-42"),
            "LG webOS TV"
        ));
    }

    #[test]
    fn test_collect_liked_track_uris_filters_local_and_unplayable() {
        let mut ui = UiState::new();
        let ok_track = sample_track("abc123", "Playable", 180_000);
        let mut local_track = sample_track("loc1", "Local", 120_000);
        local_track.uri = "spotify:local:Artist:Album:Song:120".into();
        let mut unplayable = sample_track("unp1", "Unavailable", 150_000);
        unplayable.is_playable = false;
        ui.liked_tracks = vec![ok_track, local_track, unplayable];

        let uris = collect_liked_track_uris(&ui, false, 0);
        assert_eq!(uris, vec!["spotify:track:abc123".to_string()]);
    }

    #[test]
    fn test_compute_wait_timeout_ms_paces_animations_and_sleeps_when_idle() {
        // Active animation paces at 60 Hz (<= 16ms)
        assert_eq!(
            compute_wait_timeout_ms(true, false, false, false, false, ScreenId::Home, 0, None, None, 0, 0, 1_000, 3),
            13
        );
        // Pending texture stream paces at 60 Hz
        assert_eq!(
            compute_wait_timeout_ms(false, true, false, false, false, ScreenId::Home, 0, None, None, 0, 0, 1_000, 0),
            16
        );
        // Backgrounded app sleeps up to 30_000 ms (or exact next Web API poll deadline)
        assert_eq!(
            compute_wait_timeout_ms(false, false, true, true, true, ScreenId::NowPlaying, 0, None, None, 0, 0, 1_000, 0),
            30_000
        );
        assert_eq!(
            compute_wait_timeout_ms(false, false, true, true, true, ScreenId::NowPlaying, 0, None, Some(12_000), 0, 0, 1_000, 0),
            12_000
        );
        // Idle paused foreground screen sleeps up to 5_000 ms (woken immediately by wake_event_loop)
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, false, false, ScreenId::Home, 0, None, None, 0, 0, 1_000, 0),
            5_000
        );
        // Login & Devices screens cap idle sleep to 1_000 ms for timely mDNS discovery responses
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, false, false, ScreenId::Login, 0, None, None, 0, 0, 1_000, 0),
            1_000
        );
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, false, false, ScreenId::Devices, 0, None, None, 0, 0, 1_000, 0),
            1_000
        );
        // Playing on rail screen wakes at exact next 250 ms progress-bar bucket
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, true, true, ScreenId::Home, 1_120, None, Some(4_000), 0, 0, 1_000, 0),
            130
        );
        // Search debounce clamps sleep to exact remaining debounce window
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, false, false, ScreenId::Search, 0, Some(280), Some(4_000), 0, 0, 1_000, 0),
            280
        );
        // Toast expiring in 45ms clamps idle sleep so banner clears promptly
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, false, false, ScreenId::Home, 0, None, None, 1_045, 0, 1_000, 0),
            45
        );
        // Rate limit expiring in 30ms clamps sleep so polling resumes promptly
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, false, false, ScreenId::Home, 0, None, None, 0, 1_030, 1_000, 0),
            30
        );
        // Playing on Lyrics & NowPlaying uses 16ms (60 FPS) for smooth timeline & lyrics interpolation
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, true, true, ScreenId::Lyrics, 500, None, Some(4_000), 0, 0, 1_000, 0),
            16
        );
        assert_eq!(
            compute_wait_timeout_ms(false, false, false, true, true, ScreenId::NowPlaying, 500, None, Some(4_000), 0, 0, 1_000, 0),
            16
        );
    }

    #[test]
    fn test_should_handle_native_end_of_track_filters_stale_and_keeps_context_repeat_gapless() {
        // 1. Drop stale EndOfTrack while a new spirc window is still activating.
        assert!(!should_handle_native_end_of_track(
            "t1",
            Some("t2"),
            Some("t2"),
            true,
            1,
            RepeatMode::Track,
        ));
        // 2. Drop stale EndOfTrack whose track_id does not match queue.current.
        assert!(!should_handle_native_end_of_track(
            "t_old",
            None,
            Some("t_cur"),
            true,
            1,
            RepeatMode::Track,
        ));
        // 3. RepeatMode::Context mid-window (remaining > 1, not dirty) stays gapless.
        assert!(!should_handle_native_end_of_track(
            "t_cur",
            None,
            Some("t_cur"),
            false,
            10,
            RepeatMode::Context,
        ));
        // 4. RepeatMode::Context at end of window (remaining <= 1) triggers wrap.
        assert!(should_handle_native_end_of_track(
            "t_cur",
            None,
            Some("t_cur"),
            false,
            1,
            RepeatMode::Context,
        ));
        // 5. RepeatMode::Track always triggers clean single replay on matching EndOfTrack.
        assert!(should_handle_native_end_of_track(
            "t_cur",
            None,
            Some("t_cur"),
            false,
            50,
            RepeatMode::Track,
        ));
    }

    #[test]
    fn test_collection_pagination_ended_clears_lockout_only_for_matching_gen() {
        let mut active = Some("spotify:collection:tracks".to_string());
        let mut pending = Some(("spotify:collection:tracks".to_string(), true));

        // Stale req_gen is ignored.
        assert!(!apply_collection_pagination_ended(
            "spotify:collection:tracks",
            3,
            4,
            &mut active,
            &mut pending,
        ));
        assert_eq!(active.as_deref(), Some("spotify:collection:tracks"));
        assert!(pending.is_some());

        // Matching req_gen clears both active_pagination_uri and pending_play_collection.
        assert!(apply_collection_pagination_ended(
            "spotify:collection:tracks",
            4,
            4,
            &mut active,
            &mut pending,
        ));
        assert!(active.is_none());
        assert!(pending.is_none());
    }

    #[test]
    fn test_sync_liked_tracks_ui_views_mirrors_collection_detail_and_clamps_focus() {
        let mut ui = UiState::new();
        ui.liked_tracks = vec![sample_track("a", "A", 180_000), sample_track("b", "B", 180_000)];
        ui.open_collection(
            "spotify:collection:tracks".into(),
            "Liked Songs".into(),
            String::new(),
            String::new(),
            ContentKind::LikedSongs,
        );
        ui.set_collection_tracks("spotify:collection:tracks", ui.liked_tracks.clone());
        ui.focus = spotirust_ui::FocusZone::CollectionTrack(1);

        // Removing the second liked track mirrors into collection_detail and clamps focus to 0.
        ui.liked_tracks.retain(|t| t.id != "b");
        sync_liked_tracks_ui_views(&mut ui);
        assert_eq!(ui.collection_detail.tracks.len(), 1);
        assert_eq!(ui.collection_total, 1);
        assert_eq!(ui.focus, spotirust_ui::FocusZone::CollectionTrack(0));
    }
}
