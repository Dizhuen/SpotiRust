//! Dedicated single-thread background paginator for full-list collection loading.
//!
//! Offloads multi-page Liked Songs, Playlist (`limit=100`), and Album track pagination off
//! `AppWorker` so foreground commands (`PlayUri`, `ToggleShuffle`, `FetchLyrics`, `Search`,
//! `PollPlayback`, `ToggleLike`) are never blocked by long collection fetches.
//!
//! Architecture:
//! - Single long-lived worker thread parked on a `Condvar` (zero thread-spawn churn).
//! - Lock-free `Arc<AtomicU64>` sequence counter checked BEFORE and AFTER every HTTP page
//!   fetch so switching playlists or calling `cancel()` aborts within at most 1 page.
//! - Uses `PagedItems::next_offset()` to advance offsets accurately even when Spotify
//!   filters `null`/local/unavailable rows, preventing silent track skips or duplicates.
//! - Interruptible 10 ms `Condvar::wait_timeout` yield between pages so foreground requests
//!   never starve while cancellations wake immediately.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use spotirust_api::SpotifyApi;
use spotirust_core::error::Error;
use spotirust_core::http::HttpTransport;
use spotirust_core::models::{AlbumSummary, Track};

/// Hard ceiling on total tracks paginated for a single collection on LG webOS 3.5.
pub const MAX_PAGINATED_TRACKS: usize = 10_000;

const PLAYLIST_PAGE_LIMIT: u32 = 100;
const LIKED_PAGE_LIMIT: u32 = 50;
const ALBUM_PAGE_LIMIT: u32 = 50;
#[cfg(not(test))]
const INTER_PAGE_YIELD: Duration = Duration::from_millis(250);
#[cfg(test)]
const INTER_PAGE_YIELD: Duration = Duration::from_millis(10);
const MAX_BG_RATE_LIMIT_RETRIES: u32 = 3;
const MAX_BG_RETRY_WAIT_SECS: u64 = 15;

#[derive(Debug)]
pub enum PaginationEvent {
    Page {
        uri: String,
        req_gen: u64,
        tracks: Vec<Track>,
        total: usize,
        offset: usize,
        append: bool,
        has_more: bool,
    },
    Error {
        uri: String,
        req_gen: u64,
        first_page: bool,
        error: Error,
    },
}

struct PaginationJob<T: HttpTransport> {
    api: Arc<SpotifyApi<T>>,
    uri: String,
    req_gen: u64,
    seq: u64,
}

struct PaginatorState<T: HttpTransport> {
    pending: Option<PaginationJob<T>>,
    shutdown: bool,
}

enum CollectionTarget {
    LikedSongs,
    Playlist(String),
    Album(String),
    Unsupported,
}

fn parse_collection_target(uri: &str) -> CollectionTarget {
    if uri == "spotify:collection:tracks" {
        return CollectionTarget::LikedSongs;
    }
    if let Some(pid) = uri
        .strip_prefix("spotify:playlist:")
        .or_else(|| uri.rsplit_once(":playlist:").map(|(_, id)| id))
        .filter(|id| !id.is_empty())
    {
        return CollectionTarget::Playlist(pid.to_string());
    }
    if let Some(aid) = uri
        .strip_prefix("spotify:album:")
        .filter(|id| !id.is_empty())
    {
        return CollectionTarget::Album(aid.to_string());
    }
    CollectionTarget::Unsupported
}

pub struct BackgroundPaginator<T: HttpTransport + Send + Sync + 'static> {
    state: Arc<Mutex<PaginatorState<T>>>,
    cvar: Arc<Condvar>,
    active_seq: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl<T: HttpTransport + Send + Sync + 'static> BackgroundPaginator<T> {
    /// Spawns a single long-lived background paginator thread that invokes `on_event`
    /// for each fetched page or terminal error.
    pub fn spawn<F>(on_event: F) -> Self
    where
        F: Fn(PaginationEvent) + Send + Sync + 'static,
    {
        let state = Arc::new(Mutex::new(PaginatorState {
            pending: None,
            shutdown: false,
        }));
        let cvar = Arc::new(Condvar::new());
        let active_seq = Arc::new(AtomicU64::new(0));
        let busy = Arc::new(AtomicBool::new(false));

        let t_state = Arc::clone(&state);
        let t_cvar = Arc::clone(&cvar);
        let t_seq = Arc::clone(&active_seq);
        let t_busy = Arc::clone(&busy);

        let handle = thread::Builder::new()
            .name("spotirust-paginator".to_string())
            .spawn(move || {
                paginator_loop(t_state, t_cvar, t_seq, t_busy, on_event);
            })
            .expect("spawn spotirust-paginator thread");

        Self {
            state,
            cvar,
            active_seq,
            busy,
            handle: Some(handle),
        }
    }

    /// Cancels any previous in-flight pagination immediately and wakes the background
    /// thread to paginate all pages of `uri`. Non-blocking (`O(1)`).
    pub fn start(&self, api: Arc<SpotifyApi<T>>, uri: String, req_gen: u64) {
        let seq = self.active_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending = Some(PaginationJob {
            api,
            uri,
            req_gen,
            seq,
        });
        self.busy.store(true, Ordering::Release);
        drop(guard);
        self.cvar.notify_one();
    }

    /// Bumps the generation sequence to cancel any active pagination loop immediately.
    pub fn cancel(&self) {
        self.active_seq.fetch_add(1, Ordering::AcqRel);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending = None;
        drop(guard);
        self.cvar.notify_one();
    }

    /// Returns `true` while a pagination job is queued or actively fetching pages.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

impl<T: HttpTransport + Send + Sync + 'static> Drop for BackgroundPaginator<T> {
    fn drop(&mut self) {
        self.active_seq.fetch_add(1, Ordering::AcqRel);
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            guard.pending = None;
        }
        self.cvar.notify_one();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn paginator_loop<T, F>(
    state: Arc<Mutex<PaginatorState<T>>>,
    cvar: Arc<Condvar>,
    active_seq: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    on_event: F,
) where
    T: HttpTransport + Send + Sync + 'static,
    F: Fn(PaginationEvent) + Send + Sync + 'static,
{
    loop {
        let job = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.shutdown && guard.pending.is_none() {
                busy.store(false, Ordering::Release);
                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.shutdown {
                busy.store(false, Ordering::Release);
                return;
            }
            busy.store(true, Ordering::Release);
            match guard.pending.take() {
                Some(j) => j,
                None => continue,
            }
        };

        run_job(&job, &state, &cvar, &active_seq, &on_event);
    }
}

fn run_job<T, F>(
    job: &PaginationJob<T>,
    state: &Arc<Mutex<PaginatorState<T>>>,
    cvar: &Arc<Condvar>,
    active_seq: &Arc<AtomicU64>,
    on_event: &F,
) where
    T: HttpTransport + Send + Sync + 'static,
    F: Fn(PaginationEvent) + Send + Sync + 'static,
{
    let target = parse_collection_target(&job.uri);
    if matches!(target, CollectionTarget::Unsupported) {
        if active_seq.load(Ordering::Acquire) == job.seq {
            on_event(PaginationEvent::Page {
                uri: job.uri.clone(),
                req_gen: job.req_gen,
                tracks: Vec::new(),
                total: 0,
                offset: 0,
                append: false,
                has_more: false,
            });
        }
        return;
    }

    let mut offset: u32 = 0;
    let mut first_page = true;
    let mut cached_album: Option<AlbumSummary> = None;
    let mut page_429_retries: u32 = 0;

    loop {
        // Check cancellation BEFORE every page fetch.
        if active_seq.load(Ordering::Acquire) != job.seq {
            break;
        }

        let page_res = match &target {
            CollectionTarget::LikedSongs => job.api.fetch_liked_songs_bg(LIKED_PAGE_LIMIT, offset),
            CollectionTarget::Playlist(pid) => {
                job.api.get_playlist_tracks_bg(pid, PLAYLIST_PAGE_LIMIT, offset)
            }
            CollectionTarget::Album(aid) => {
                if let Some(ref album_meta) = cached_album {
                    job.api
                        .fetch_album_tracks_bg(aid, ALBUM_PAGE_LIMIT, offset)
                        .map(|mut page| {
                            for track in &mut page.items {
                                if track.album.images.is_empty() || track.album.id.is_empty() {
                                    track.album = album_meta.clone();
                                }
                            }
                            page
                        })
                } else {
                    let res = job.api.get_album_tracks_bg(aid, ALBUM_PAGE_LIMIT, offset);
                    if let Ok(ref page) = res {
                        if let Some(t) = page
                            .items
                            .iter()
                            .find(|t| !t.album.id.is_empty() && !t.album.images.is_empty())
                        {
                            cached_album = Some(t.album.clone());
                        }
                    }
                    res
                }
            }
            CollectionTarget::Unsupported => break,
        };

        // Check cancellation AFTER every page fetch so stale pages/errors are never emitted.
        if active_seq.load(Ordering::Acquire) != job.seq {
            break;
        }

        match page_res {
            Ok(page) => {
                page_429_retries = 0;
                let total = page.total as usize;
                let next_off = page
                    .next_offset()
                    .filter(|&n| n > offset && (n as usize) < MAX_PAGINATED_TRACKS);
                // Keep advancing even when an entire page of 100 rows is null/local (got == 0);
                // `next_off` already enforces strict forward progress (`n > offset`) and cap.
                let has_more = next_off.is_some();

                on_event(PaginationEvent::Page {
                    uri: job.uri.clone(),
                    req_gen: job.req_gen,
                    tracks: page.items,
                    total,
                    offset: offset as usize,
                    append: !first_page,
                    has_more,
                });
                first_page = false;

                if !has_more {
                    break;
                }
                offset = next_off.unwrap();

                // Interruptible inter-page yield so foreground AppWorker requests never starve
                // while cancel() or a new start() wakes immediately.
                wait_interruptible(state, cvar, active_seq, job.seq, INTER_PAGE_YIELD);
            }
            Err(Error::RateLimited { retry_after_secs })
                if page_429_retries < MAX_BG_RATE_LIMIT_RETRIES =>
            {
                page_429_retries += 1;
                let wait = Duration::from_secs(retry_after_secs.max(1).min(MAX_BG_RETRY_WAIT_SECS));
                if !wait_interruptible(state, cvar, active_seq, job.seq, wait) {
                    break;
                }
            }
            Err(error) => {
                on_event(PaginationEvent::Error {
                    uri: job.uri.clone(),
                    req_gen: job.req_gen,
                    first_page,
                    error,
                });
                break;
            }
        }
    }
}

/// Waits up to `dur` on `cvar`, waking immediately on `cancel()`, a new `start()`, or `Drop`.
/// Returns `true` if the job is still active after the wait, or `false` if interrupted/cancelled.
fn wait_interruptible<T: HttpTransport>(
    state: &Arc<Mutex<PaginatorState<T>>>,
    cvar: &Arc<Condvar>,
    active_seq: &Arc<AtomicU64>,
    job_seq: u64,
    dur: Duration,
) -> bool {
    let deadline = Instant::now() + dur;
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if guard.shutdown || guard.pending.is_some() || active_seq.load(Ordering::Acquire) != job_seq
        {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let (next_guard, timeout_res) = cvar
            .wait_timeout(guard, deadline - now)
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
        if timeout_res.timed_out() {
            return !guard.shutdown
                && guard.pending.is_none()
                && active_seq.load(Ordering::Acquire) == job_seq;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_auth::{TokenManager, TokenSet};
    use spotirust_core::error::Result;
    use spotirust_core::http::{HttpRequest, HttpResponse};
    use std::sync::mpsc;

    fn valid_token_manager() -> Arc<TokenManager> {
        Arc::new(TokenManager::new(Some(TokenSet {
            access_token: "TEST_TOKEN".to_string(),
            refresh_token: "TEST_REFRESH".to_string(),
            expires_at_epoch: 4_000_000_000,
            scope: "playlist-read-private user-library-read".to_string(),
            client_id: "0123456789abcdef0123456789abcdef".to_string(),
        })))
    }

    fn parse_query_u32(url: &str, key: &str) -> u32 {
        let query = match url.split_once('?') {
            Some((_, q)) => q,
            None => return 0,
        };
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == key {
                    return v.parse::<u32>().unwrap_or(0);
                }
            }
        }
        0
    }

    fn build_playlist_page_json(
        offset: u32,
        limit: u32,
        total: u32,
        null_indices: &[u32],
    ) -> Vec<u8> {
        let end = (offset + limit).min(total);
        let mut items = String::new();
        for idx in offset..end {
            if !items.is_empty() {
                items.push(',');
            }
            if null_indices.contains(&idx) {
                items.push_str(r#"{"track":null}"#);
            } else {
                items.push_str(&format!(
                    r#"{{"track":{{"id":"tr{i}","uri":"spotify:track:tr{i}","name":"Track {i}","duration_ms":180000,"artists":[{{"id":"ar1","uri":"spotify:artist:ar1","name":"Artist"}}],"album":{{"id":"al1","uri":"spotify:album:al1","name":"Album","images":[]}}}}}}"#,
                    i = idx
                ));
            }
        }
        let next_json = if end < total {
            format!(
                r#""https://api.spotify.com/v1/playlists/pl1/items?limit={}&offset={}""#,
                limit, end
            )
        } else {
            "null".to_string()
        };
        format!(
            r#"{{"items":[{}],"total":{},"limit":{},"offset":{},"next":{}}}"#,
            items, total, limit, offset, next_json
        )
        .into_bytes()
    }

    struct PlaylistMockTransport {
        total: u32,
        null_indices: Vec<u32>,
        delay: Duration,
        requested: Arc<Mutex<Vec<(String, u32, u32)>>>,
    }

    impl HttpTransport for PlaylistMockTransport {
        fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            let limit = parse_query_u32(&req.url, "limit");
            let offset = parse_query_u32(&req.url, "offset");
            self.requested
                .lock()
                .unwrap()
                .push((req.url.clone(), limit, offset));
            let body = build_playlist_page_json(offset, limit, self.total, &self.null_indices);
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body,
            })
        }
    }

    #[test]
    fn test_paginator_250_track_playlist_3_pages_of_100_and_non_blocking_start() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let transport = PlaylistMockTransport {
            total: 250,
            null_indices: vec![],
            delay: Duration::from_millis(25),
            requested: Arc::clone(&requested),
        };
        let api = Arc::new(
            SpotifyApi::new(transport, valid_token_manager()).with_retry_sleep(false),
        );

        let (tx, rx) = mpsc::channel();
        let paginator = BackgroundPaginator::spawn(move |ev| {
            let _ = tx.send(ev);
        });

        let t0 = Instant::now();
        paginator.start(api, "spotify:playlist:pl250".to_string(), 7);
        let start_elapsed = t0.elapsed();
        assert!(
            start_elapsed < Duration::from_millis(5),
            "start() must be non-blocking (< 5 ms), took {:?}",
            start_elapsed
        );
        assert!(paginator.is_busy());

        let mut pages = Vec::new();
        for _ in 0..3 {
            let ev = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("expected page event");
            match ev {
                PaginationEvent::Page {
                    uri,
                    req_gen,
                    tracks,
                    total,
                    offset,
                    append,
                    has_more,
                } => {
                    assert_eq!(uri, "spotify:playlist:pl250");
                    assert_eq!(req_gen, 7);
                    assert_eq!(total, 250);
                    pages.push((tracks.len(), offset, append, has_more));
                }
                PaginationEvent::Error { error, .. } => panic!("unexpected error: {}", error),
            }
        }

        assert_eq!(
            pages,
            vec![
                (100, 0, false, true),
                (100, 100, true, true),
                (50, 200, true, false),
            ]
        );

        // Verify Spotify playlist limit=100 was used on all 3 requests
        let reqs = requested.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].1, 100);
        assert_eq!(reqs[0].2, 0);
        assert_eq!(reqs[1].1, 100);
        assert_eq!(reqs[1].2, 100);
        assert_eq!(reqs[2].1, 100);
        assert_eq!(reqs[2].2, 200);
    }

    #[test]
    fn test_paginator_next_offset_accuracy_with_null_filtered_rows() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        // 215 total rows, with 5 null/unavailable rows inside page 0 and 3 inside page 1.
        // Without next_offset(), offset += got would drift to 95 and duplicate tracks 95..99.
        let transport = PlaylistMockTransport {
            total: 215,
            null_indices: vec![2, 17, 44, 88, 99, 105, 150, 199],
            delay: Duration::ZERO,
            requested: Arc::clone(&requested),
        };
        let api = Arc::new(
            SpotifyApi::new(transport, valid_token_manager()).with_retry_sleep(false),
        );

        let (tx, rx) = mpsc::channel();
        let paginator = BackgroundPaginator::spawn(move |ev| {
            let _ = tx.send(ev);
        });
        paginator.start(api, "spotify:user:alice:playlist:pl_nulls".to_string(), 11);

        let mut all_ids = Vec::new();
        let mut offsets = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(3)).expect("page") {
                PaginationEvent::Page {
                    tracks,
                    offset,
                    has_more,
                    ..
                } => {
                    offsets.push(offset);
                    all_ids.extend(tracks.into_iter().map(|t| t.id));
                    if !has_more {
                        break;
                    }
                }
                PaginationEvent::Error { error, .. } => panic!("unexpected error: {}", error),
            }
        }

        // Offsets must advance strictly by page.limit (0 -> 100 -> 200), not by filtered len (95)
        assert_eq!(offsets, vec![0, 100, 200]);
        // 215 total - 8 nulls = 207 unique tracks, zero duplicates
        assert_eq!(all_ids.len(), 207);
        let unique: std::collections::HashSet<&String> = all_ids.iter().collect();
        assert_eq!(unique.len(), 207);
        assert!(all_ids.iter().any(|id| id == "tr214"));
        assert!(!all_ids.iter().any(|id| id == "tr99"));
    }

    #[test]
    fn test_paginator_cancels_mid_flight_on_new_start() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let transport = PlaylistMockTransport {
            total: 500,
            null_indices: vec![],
            delay: Duration::from_millis(40),
            requested: Arc::clone(&requested),
        };
        let api = Arc::new(
            SpotifyApi::new(transport, valid_token_manager()).with_retry_sleep(false),
        );

        let (tx, rx) = mpsc::channel();
        let paginator = BackgroundPaginator::spawn(move |ev| {
            let _ = tx.send(ev);
        });

        // Start a slow 5-page playlist (gen=1)
        paginator.start(Arc::clone(&api), "spotify:playlist:old_pl".to_string(), 1);

        // Wait for page 0 of gen=1, then immediately switch to gen=2
        let first = rx.recv_timeout(Duration::from_secs(3)).expect("gen 1 page 0");
        match first {
            PaginationEvent::Page {
                uri,
                req_gen,
                offset,
                ..
            } => {
                assert_eq!(uri, "spotify:playlist:old_pl");
                assert_eq!(req_gen, 1);
                assert_eq!(offset, 0);
            }
            PaginationEvent::Error { error, .. } => panic!("unexpected error: {}", error),
        }

        let switch_start = Instant::now();
        paginator.start(Arc::clone(&api), "spotify:playlist:new_pl".to_string(), 2);
        assert!(switch_start.elapsed() < Duration::from_millis(5));

        // Collect all subsequent events until gen=2 finishes
        let mut gen1_after_switch = 0usize;
        let mut gen2_pages = 0usize;
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("next event") {
                PaginationEvent::Page {
                    uri,
                    req_gen,
                    has_more,
                    ..
                } => {
                    if req_gen == 1 {
                        gen1_after_switch += 1;
                    } else if req_gen == 2 {
                        assert_eq!(uri, "spotify:playlist:new_pl");
                        gen2_pages += 1;
                        if !has_more {
                            break;
                        }
                    }
                }
                PaginationEvent::Error { error, .. } => panic!("unexpected error: {}", error),
            }
        }

        assert_eq!(
            gen1_after_switch, 0,
            "stale gen=1 pages must not be emitted after switching to gen=2"
        );
        assert_eq!(gen2_pages, 5);

        // Old playlist should have aborted after at most 1 page (not fetched all 5 pages)
        let old_calls = requested
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, _, _)| u.contains("old_pl"))
            .count();
        assert!(
            old_calls <= 2,
            "expected old_pl to abort immediately, got {} HTTP calls",
            old_calls
        );
    }

    #[test]
    fn test_paginator_cancel_and_liked_songs_limit_50() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let transport = PlaylistMockTransport {
            total: 120,
            null_indices: vec![],
            delay: Duration::ZERO,
            requested: Arc::clone(&requested),
        };
        let api = Arc::new(
            SpotifyApi::new(transport, valid_token_manager()).with_retry_sleep(false),
        );

        let (tx, rx) = mpsc::channel();
        let paginator = BackgroundPaginator::spawn(move |ev| {
            let _ = tx.send(ev);
        });
        paginator.start(Arc::clone(&api), "spotify:collection:tracks".to_string(), 42);

        let mut pages = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(3)).expect("liked page") {
                PaginationEvent::Page {
                    uri,
                    req_gen,
                    tracks,
                    offset,
                    append,
                    has_more,
                    ..
                } => {
                    assert_eq!(uri, "spotify:collection:tracks");
                    assert_eq!(req_gen, 42);
                    pages.push((tracks.len(), offset, append, has_more));
                    if !has_more {
                        break;
                    }
                }
                PaginationEvent::Error { error, .. } => panic!("unexpected error: {}", error),
            }
        }
        assert_eq!(
            pages,
            vec![
                (50, 0, false, true),
                (50, 50, true, true),
                (20, 100, true, false),
            ]
        );
        // Wait briefly for worker to park and clear busy flag
        let deadline = Instant::now() + Duration::from_millis(200);
        while paginator.is_busy() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!paginator.is_busy());

        // Explicit cancel() is non-blocking and safe when idle
        paginator.cancel();
        assert!(!paginator.is_busy());
    }

    #[test]
    fn test_paginator_all_null_middle_page_continues_without_dropping_tail() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        // 250 total rows: 0..100 valid, 100..200 ALL null (got == 0), 200..250 valid.
        let null_middle: Vec<u32> = (100..200).collect();
        let transport = PlaylistMockTransport {
            total: 250,
            null_indices: null_middle,
            delay: Duration::ZERO,
            requested: Arc::clone(&requested),
        };
        let api = Arc::new(
            SpotifyApi::new(transport, valid_token_manager()).with_retry_sleep(false),
        );

        let (tx, rx) = mpsc::channel();
        let paginator = BackgroundPaginator::spawn(move |ev| {
            let _ = tx.send(ev);
        });
        paginator.start(api, "spotify:playlist:all_null_mid".to_string(), 99);

        let mut offsets = Vec::new();
        let mut counts = Vec::new();
        let mut all_ids = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(3)).expect("page") {
                PaginationEvent::Page {
                    tracks,
                    offset,
                    has_more,
                    ..
                } => {
                    offsets.push(offset);
                    counts.push(tracks.len());
                    all_ids.extend(tracks.into_iter().map(|t| t.id));
                    if !has_more {
                        break;
                    }
                }
                PaginationEvent::Error { error, .. } => panic!("unexpected error: {}", error),
            }
        }

        assert_eq!(offsets, vec![0, 100, 200]);
        assert_eq!(counts, vec![100, 0, 50]);
        assert_eq!(all_ids.len(), 150);
        assert_eq!(all_ids.first().map(String::as_str), Some("tr0"));
        assert_eq!(all_ids.last().map(String::as_str), Some("tr249"));
    }

    #[test]
    fn test_paginator_429_does_not_block_foreground_and_cancel_interrupts_backoff() {
        struct RateLimit429Transport {
            saw_429: Arc<AtomicBool>,
        }
        impl HttpTransport for RateLimit429Transport {
            fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
                if req.url.contains("/search") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: vec![],
                        body: br#"{"tracks":{"items":[],"total":0,"limit":10,"offset":0,"next":null}}"#
                            .to_vec(),
                    });
                }
                self.saw_429.store(true, Ordering::Release);
                Ok(HttpResponse {
                    status: 429,
                    headers: vec![("Retry-After".to_string(), "2".to_string())],
                    body: br#"{"error":{"status":429,"message":"Too Many Requests"}}"#.to_vec(),
                })
            }
        }

        let saw_429 = Arc::new(AtomicBool::new(false));
        // Keep retry_sleep_enabled = true (default) to prove shared cooldown_until is NOT poisoned.
        let api = Arc::new(SpotifyApi::new(
            RateLimit429Transport {
                saw_429: Arc::clone(&saw_429),
            },
            valid_token_manager(),
        ));

        let paginator = BackgroundPaginator::spawn(|_ev| {});
        paginator.start(Arc::clone(&api), "spotify:playlist:rl_test".to_string(), 5);

        // Wait until background paginator has received the HTTP 429 and entered its 2s backoff.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !saw_429.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(saw_429.load(Ordering::Acquire), "expected background 429");
        // Small settle so paginator is inside wait_interruptible(2s)
        thread::sleep(Duration::from_millis(10));

        // (a) Foreground api.search(...) on the SAME Arc<SpotifyApi> must NOT be blocked by the 2s 429!
        let fg_start = Instant::now();
        let search_res = api.search("daft", &["track"], 10, 0);
        let fg_elapsed = fg_start.elapsed();
        assert!(search_res.is_ok(), "foreground search should succeed: {:?}", search_res);
        assert!(
            fg_elapsed < Duration::from_millis(50),
            "foreground search was blocked by background 429! took {:?}",
            fg_elapsed
        );
        assert!(!api.is_cooling_down(), "shared cooldown_until must remain untouched");

        // (b) paginator.cancel() must interrupt the 2s 429 backoff in < 50 ms!
        let cancel_start = Instant::now();
        paginator.cancel();
        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while paginator.is_busy() && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(1));
        }
        let cancel_elapsed = cancel_start.elapsed();
        assert!(!paginator.is_busy(), "paginator should be idle after cancel");
        assert!(
            cancel_elapsed < Duration::from_millis(50),
            "cancel() did not interrupt 429 backoff promptly: took {:?}",
            cancel_elapsed
        );
    }
}
