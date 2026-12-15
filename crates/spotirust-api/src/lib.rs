//! Zero-dependency Spotify Web API client for SpotiRust (LG webOS 3.5, `rustc 1.63.0`).
//!
//! Incorporates battle-tested Spotifast patterns:
//! - Single-flight 401 auto-refresh & account-generation guard via `TokenManager`
//! - Client-wide shared 429 `Retry-After` cooldown (capped at 30s, max 3 retries) + `QUOTA_EXCEEDED`
//! - 1 automatic retry on `500..=504` for idempotent `GET` requests
//! - Resilient JSON parsing with null-playlist filtering & 2026 `item`/`track` compatibility
//! - Full 6-category Search (`track,artist,album,playlist,show,episode`) with pagination, filtering,
//!   UTF-8/Cyrillic percent-encoding, debouncer & generation cancellation tokens
//! - Complete Library coverage: Liked Songs, Playlists, Saved Albums, Followed Artists (cursor-paged
//!   + top tracks + albums), Saved Shows & Episodes, Recently Played, Top Tracks/Artists, Recommendations
//! - Home feed combining recently played, top tracks/artists, new releases, Made for you,
//!   and Your top mixes (English + Russian) with 10-minute cache & cross-account generation guard
//! - Track Radio with automatic fallback to artist top tracks + related artists on 404/403
//! - Adaptive playback polling scheduler (`polling::PollingScheduler`)

pub mod account_cache;
pub mod parser;
pub mod polling;

use spotirust_auth::{now_epoch_secs, TokenManager};
use spotirust_core::error::{Error, Result};
use spotirust_core::http::{url_encode, url_encode_into, HttpMethod, HttpRequest, HttpTransport, QueryBuilder};
use spotirust_core::json::JsonValue;
use spotirust_core::models::{
    AlbumSummary, ArtistPage, ArtistProfile, ArtistSummary, ConnectDevice, ContentKind, EpisodeSummary,
    FullSearchResults, HomeFeed, HomeShelf, PlayHistoryEntry, PlaybackState, PlaylistSummary,
    PositionedItem, RadioStation, RepeatMode, SearchFilter, SearchResults, ShortcutCard,
    ShowSummary, Track, UserProfile,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
pub const MAX_RETRY_AFTER_SECS: u64 = 30;
pub const MAX_RATE_LIMIT_RETRIES: u32 = 3;
pub const HOME_CACHE_TTL_SECS: u64 = 600;
pub const MAX_SEARCH_OFFSET: u32 = 1000;
pub const DEFAULT_DEV_SEARCH_LIMIT: u32 = 10;
pub const DEFAULT_SEARCH_DEBOUNCE_MS: u64 = 300;
pub const MAX_LIBRARY_BATCH_IDS: usize = 50;
pub const MAX_ALBUM_BATCH_IDS: usize = 20;
pub const SERVER_ERROR_RETRY_DELAY: Duration = Duration::from_millis(800);
/// Spotify DJ context URI that cannot be played as a standard playlist (Spotifast pattern).
pub const UNSUPPORTED_DJ_URI: &str = "spotify:playlist:37i9dQZF1EYkqdzj48dyYq";

/// Generic paginated response slice returned by Spotify offset-based collection endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagedItems<T> {
    pub items: Vec<T>,
    pub total: u32,
    pub limit: u32,
    pub offset: u32,
    pub next: Option<String>,
}

impl<T> Default for PagedItems<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: 0,
            limit: 0,
            offset: 0,
            next: None,
        }
    }
}

impl<T> PagedItems<T> {
    /// Returns the next offset if another page exists (Spotifast `Page::next_offset` logic).
    pub fn next_offset(&self) -> Option<u32> {
        let consumed = self.limit.max(self.items.len() as u32);
        if self.next.is_some() && consumed > 0 {
            Some(self.offset.saturating_add(consumed))
        } else {
            None
        }
    }

    pub fn has_more(&self) -> bool {
        self.next_offset().is_some()
    }
}

/// Cursor-paginated response slice returned by `/me/following` and `/me/player/recently-played`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPagedItems<T> {
    pub items: Vec<T>,
    pub total: Option<u32>,
    pub next: Option<String>,
    pub after: Option<String>,
    pub before: Option<String>,
}

impl<T> Default for CursorPagedItems<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: None,
            next: None,
            after: None,
            before: None,
        }
    }
}

impl<T> CursorPagedItems<T> {
    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }
}

/// Current playback queue returned by `/me/player/queue`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueueState {
    pub currently_playing: Option<Track>,
    pub queue: Vec<Track>,
}

/// Cancellation helper for debounced / incremental search queries.
#[derive(Debug, Default)]
pub struct SearchGeneration {
    counter: AtomicU64,
}

impl SearchGeneration {
    pub fn new() -> Self {
        Self {
            counter: AtomicU64::new(0),
        }
    }

    /// Starts a new search generation and returns its ticket number.
    pub fn next(&self) -> u64 {
        self.counter.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Returns the latest active search generation.
    pub fn current(&self) -> u64 {
        self.counter.load(Ordering::SeqCst)
    }

    /// Returns `true` if `ticket` is still the latest search generation.
    pub fn is_current(&self, ticket: u64) -> bool {
        self.current() == ticket
    }

    /// Invalidates all in-flight searches.
    pub fn cancel(&self) -> u64 {
        self.next()
    }
}

/// Deterministic input debouncer paired with [`SearchGeneration`] so rapid keystrokes coalesce
/// into a single search request and stale responses are discarded.
#[derive(Debug)]
pub struct SearchDebouncer {
    debounce_ms: u64,
    pending_query: Option<String>,
    last_input_ms: Option<u64>,
    generation: SearchGeneration,
}

impl Default for SearchDebouncer {
    fn default() -> Self {
        Self::new(DEFAULT_SEARCH_DEBOUNCE_MS)
    }
}

impl SearchDebouncer {
    pub fn new(debounce_ms: u64) -> Self {
        Self {
            debounce_ms,
            pending_query: None,
            last_input_ms: None,
            generation: SearchGeneration::new(),
        }
    }

    pub fn generation(&self) -> &SearchGeneration {
        &self.generation
    }

    /// Records a new keystroke; cancels any previous in-flight search immediately.
    pub fn on_input(&mut self, query: &str, now_ms: u64) {
        self.generation.cancel();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            self.pending_query = None;
            self.last_input_ms = None;
        } else {
            self.pending_query = Some(trimmed.to_string());
            self.last_input_ms = Some(now_ms);
        }
    }

    /// Returns `Some((query, ticket))` once the debounce window has elapsed since the last keystroke.
    pub fn poll_ready(&mut self, now_ms: u64) -> Option<(String, u64)> {
        let ts = self.last_input_ms?;
        if now_ms.saturating_sub(ts) < self.debounce_ms {
            return None;
        }
        let query = self.pending_query.take()?;
        self.last_input_ms = None;
        let ticket = self.generation.next();
        Some((query, ticket))
    }

    /// Commits a search immediately (e.g. pressing Enter or clicking a recent search).
    pub fn commit_immediately(&mut self, query: &str) -> Option<(String, u64)> {
        self.pending_query = None;
        self.last_input_ms = None;
        let trimmed = query.trim();
        if trimmed.is_empty() {
            self.generation.cancel();
            return None;
        }
        let ticket = self.generation.next();
        Some((trimmed.to_string(), ticket))
    }

    pub fn is_current(&self, ticket: u64) -> bool {
        self.generation.is_current(ticket)
    }

    pub fn cancel(&mut self) {
        self.pending_query = None;
        self.last_input_ms = None;
        self.generation.cancel();
    }

    pub fn has_pending(&self) -> bool {
        self.pending_query.is_some()
    }
}

struct CachedHome {
    generation: u64,
    feed: HomeFeed,
}

struct HomeCacheState {
    cached: Option<CachedHome>,
    in_flight: bool,
    active_account_id: Option<String>,
}

struct HomeInFlightGuard<'a> {
    state: &'a Mutex<HomeCacheState>,
    cvar: &'a Condvar,
    active: bool,
}

impl<'a> HomeInFlightGuard<'a> {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl<'a> Drop for HomeInFlightGuard<'a> {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = false;
            self.cvar.notify_all();
        }
    }
}

/// Authenticated Spotify Web API client parameterized over any [`HttpTransport`].
const MAX_IN_FLIGHT_REQUESTS: usize = 4;
const QUOTA_COOLDOWN_SECS: u64 = 60;
const ARTIST_PAGE_CACHE_CAP: usize = 16;
const ARTIST_PAGE_TTL_SECS: u64 = 15 * 60;

/// Spotifast-aligned concurrency limiter capping simultaneous Spotify Web API requests.
struct InFlightLimiter {
    active: Mutex<usize>,
    cvar: Condvar,
    max: usize,
}

impl InFlightLimiter {
    fn new(max: usize) -> Self {
        Self {
            active: Mutex::new(0),
            cvar: Condvar::new(),
            max: max.max(1),
        }
    }

    fn acquire(&self) -> InFlightPermit<'_> {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *guard >= self.max {
            guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        *guard += 1;
        InFlightPermit { limiter: self }
    }
}

struct InFlightPermit<'a> {
    limiter: &'a InFlightLimiter,
}

impl<'a> Drop for InFlightPermit<'a> {
    fn drop(&mut self) {
        let mut guard = self.limiter.active.lock().unwrap_or_else(|e| e.into_inner());
        *guard = guard.saturating_sub(1);
        self.limiter.cvar.notify_one();
    }
}

struct CachedArtistEntry {
    artist_id: String,
    generation: u64,
    fetched_at: Instant,
    page: ArtistPage,
}

pub struct SpotifyApi<T: HttpTransport> {
    transport: T,
    tokens: Arc<TokenManager>,
    base_url: String,
    home_cache: Mutex<HomeCacheState>,
    home_cvar: Condvar,
    cache_dir: Option<PathBuf>,
    cooldown_until: Mutex<Option<Instant>>,
    quota_cooldown_until: Mutex<Option<Instant>>,
    in_flight: InFlightLimiter,
    artist_cache: Mutex<Vec<CachedArtistEntry>>,
    queue_write_lock: Mutex<()>,
    retry_sleep_enabled: bool,
    last_retry_after_secs: AtomicU64,
}

impl<T: HttpTransport> SpotifyApi<T> {
    pub fn new(transport: T, tokens: Arc<TokenManager>) -> Self {
        Self {
            transport,
            tokens,
            base_url: SPOTIFY_API_BASE.to_string(),
            home_cache: Mutex::new(HomeCacheState {
                cached: None,
                in_flight: false,
                active_account_id: None,
            }),
            home_cvar: Condvar::new(),
            cache_dir: None,
            cooldown_until: Mutex::new(None),
            quota_cooldown_until: Mutex::new(None),
            in_flight: InFlightLimiter::new(MAX_IN_FLIGHT_REQUESTS),
            artist_cache: Mutex::new(Vec::with_capacity(ARTIST_PAGE_CACHE_CAP)),
            queue_write_lock: Mutex::new(()),
            retry_sleep_enabled: true,
            last_retry_after_secs: AtomicU64::new(0),
        }
    }

    /// Configures an optional directory for persistent account-scoped disk cache snapshots.
    pub fn with_cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cache_dir = Some(dir.into());
        self
    }

    /// Updates the persistent account-scoped disk cache directory at runtime.
    pub fn set_cache_dir(&mut self, dir: Option<PathBuf>) {
        self.cache_dir = dir;
    }

    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    /// Records the verified Spotify account ID used to scope persistent disk snapshots.
    pub fn set_active_account_id(&self, account_id: Option<String>) {
        let mut guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.active_account_id = account_id.filter(|s| !s.is_empty());
    }

    /// Overrides the API base URL (useful for custom proxies or tests).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Enables or disables real `thread::sleep` during 429/5xx retries (disable in unit tests).
    pub fn with_retry_sleep(mut self, enabled: bool) -> Self {
        self.retry_sleep_enabled = enabled;
        self
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn tokens(&self) -> &Arc<TokenManager> {
        &self.tokens
    }

    /// Returns the last capped `Retry-After` wait in seconds observed on HTTP 429.
    pub fn last_retry_after_secs(&self) -> u64 {
        self.last_retry_after_secs.load(Ordering::SeqCst)
    }

    /// Returns `true` if a client-wide 429 cooldown is currently active.
    pub fn is_cooling_down(&self) -> bool {
        let guard = self.cooldown_until.lock().unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(until) => until > Instant::now(),
            None => false,
        }
    }

    /// Returns `true` if Spotify Development Mode `QUOTA_EXCEEDED` cooldown is active.
    pub fn is_quota_exhausted_cooling(&self) -> bool {
        let guard = self
            .quota_cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(until) => until > Instant::now(),
            None => false,
        }
    }

    fn record_quota_exhausted(&self, wait_secs: u64) {
        let secs = wait_secs.max(QUOTA_COOLDOWN_SECS);
        let target = Instant::now() + Duration::from_secs(secs);
        let mut guard = self
            .quota_cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(existing) if existing >= target => {}
            _ => *guard = Some(target),
        }
        self.last_retry_after_secs.store(secs, Ordering::SeqCst);
    }

    pub fn is_home_cache_fresh(&self, max_age_secs: u64) -> bool {
        self.cache_dir
            .as_deref()
            .map(|d| account_cache::is_home_fresh(d, max_age_secs))
            .unwrap_or(false)
    }

    pub fn is_profile_cache_fresh(&self, max_age_secs: u64) -> bool {
        self.cache_dir
            .as_deref()
            .map(|d| account_cache::is_profile_fresh(d, max_age_secs))
            .unwrap_or(false)
    }

    pub fn is_library_cache_fresh(&self, max_age_secs: u64) -> bool {
        self.cache_dir
            .as_deref()
            .map(|d| account_cache::is_library_fresh(d, max_age_secs))
            .unwrap_or(false)
    }

    pub fn is_liked_cache_fresh(&self, max_age_secs: u64) -> bool {
        self.cache_dir
            .as_deref()
            .map(|d| account_cache::is_liked_fresh(d, max_age_secs))
            .unwrap_or(false)
    }

    fn extend_cooldown(&self, wait: Duration) {
        let target = Instant::now() + wait;
        let mut guard = self.cooldown_until.lock().unwrap_or_else(|e| e.into_inner());
        let next = match *guard {
            Some(existing) if existing > target => existing,
            _ => target,
        };
        *guard = Some(next);
    }

    fn wait_for_cooldown(&self) {
        if !self.retry_sleep_enabled {
            return;
        }
        loop {
            let until = {
                let guard = self.cooldown_until.lock().unwrap_or_else(|e| e.into_inner());
                *guard
            };
            match until {
                Some(t) => {
                    let now = Instant::now();
                    if t <= now {
                        return;
                    }
                    thread::sleep(t - now);
                }
                None => return,
            }
        }
    }

    /// Clears the in-memory Home feed cache.
    pub fn invalidate_home_cache(&self) {
        let mut guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.cached = None;
    }

    // ========================================================================
    // Unified Authenticated Request Engine
    // ========================================================================

    /// Executes an authenticated Spotify Web API request returning parsed JSON.
    ///
    /// - Injects `Authorization: Bearer <token>`
    /// - Respects client-wide `cooldown_until` across all threads
    /// - Automatically refreshes token once on HTTP 401 via `TokenManager`
    /// - Enforces account generation check so signed-out/switched sessions are rejected
    /// - Detects `QUOTA_EXCEEDED` immediately as `Error::QuotaExhausted`
    /// - Respects `Retry-After` on HTTP 429 (capped at 30s, max 3 retries)
    /// - Retries idempotent `GET` requests once on HTTP `500..=504`
    pub fn request_json(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<&JsonValue>,
    ) -> Result<JsonValue> {
        self.request_json_mode(method, path, body, false)
    }

    /// Internal request executor. When `fail_fast_429` is `true` (used by background paginator
    /// `*_bg` methods), never waits on or extends the shared `cooldown_until` and never sleeps
    /// on 429/5xx, returning `Err(Error::RateLimited { retry_after_secs })` immediately so
    /// foreground `AppWorker` requests are never stalled by background pagination.
    fn request_json_mode(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<&JsonValue>,
        fail_fast_429: bool,
    ) -> Result<JsonValue> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else if path.starts_with('/') {
            format!("{}{}", self.base_url, path)
        } else {
            format!("{}/{}", self.base_url, path)
        };

        let (mut token, mut gen) = self.tokens.ensure_valid_token(&self.transport)?;
        let serialized_body: Option<Vec<u8>> = body.map(|v| v.to_json_string().into_bytes());
        if self.is_quota_exhausted_cooling() {
            return Err(Error::QuotaExhausted);
        }
        let _permit = self.in_flight.acquire();
        let mut auth_retried = false;
        let mut server_retried = false;
        let mut rate_limit_retries: u32 = 0;

        loop {
            if !fail_fast_429 {
                self.wait_for_cooldown();
            }

            let mut req = match method {
                HttpMethod::Get => HttpRequest::get(&url),
                HttpMethod::Post => match &serialized_body {
                    Some(bytes) => HttpRequest::post(&url, bytes.clone())
                        .with_header("Content-Type", "application/json"),
                    None => HttpRequest::post(&url, Vec::new()),
                },
                HttpMethod::Put => match &serialized_body {
                    Some(bytes) => HttpRequest::put(&url, Some(bytes.clone()))
                        .with_header("Content-Type", "application/json"),
                    None => HttpRequest::put(&url, None),
                },
                HttpMethod::Delete => {
                    let r = HttpRequest::delete(&url);
                    match &serialized_body {
                        Some(bytes) => r
                            .with_body(bytes.clone())
                            .with_header("Content-Type", "application/json"),
                        None => r,
                    }
                }
            };
            req = req.with_bearer(&token);

            let resp = self.transport.execute(&req)?;

            // Verify account generation did not change while request was in flight
            if self.tokens.generation() != gen {
                return Err(Error::SignInExpired);
            }

            if resp.status == 401 {
                if !auth_retried {
                    let (new_tok, new_gen) =
                        self.tokens
                            .refresh_on_unauthorized(&self.transport, &token, gen)?;
                    token = new_tok;
                    gen = new_gen;
                    auth_retried = true;
                    continue;
                }
                return Err(Error::SignInExpired);
            }

            if resp.status == 429 {
                let text = resp.as_str().unwrap_or("");
                let (_, reason) = parser::parse_api_error(text);
                if reason.as_deref() == Some("QUOTA_EXCEEDED") || text.contains("QUOTA_EXCEEDED") {
                    let raw_wait = resp.retry_after_secs().unwrap_or(QUOTA_COOLDOWN_SECS);
                    self.record_quota_exhausted(raw_wait);
                    return Err(Error::QuotaExhausted);
                }
                let raw_wait = resp.retry_after_secs().unwrap_or(1);
                let wait_secs = raw_wait.max(1).min(MAX_RETRY_AFTER_SECS);
                if fail_fast_429 {
                    return Err(Error::RateLimited {
                        retry_after_secs: wait_secs,
                    });
                }
                self.last_retry_after_secs
                    .store(wait_secs, Ordering::SeqCst);
                self.extend_cooldown(Duration::from_secs(wait_secs));
                if rate_limit_retries >= MAX_RATE_LIMIT_RETRIES {
                    return Err(Error::RateLimited {
                        retry_after_secs: wait_secs,
                    });
                }
                rate_limit_retries += 1;
                continue;
            }

            // Spotifast pattern: 1 automatic retry on transient 5xx for idempotent GET
            if !fail_fast_429
                && method == HttpMethod::Get
                && (500..=504).contains(&resp.status)
                && !server_retried
            {
                server_retried = true;
                if self.retry_sleep_enabled {
                    thread::sleep(SERVER_ERROR_RETRY_DELAY);
                }
                continue;
            }

            if resp.status >= 200 && resp.status < 300 {
                if resp.status == 204 || resp.body.is_empty() {
                    return Ok(JsonValue::Null);
                }
                let text = resp.as_str()?;
                if text.trim().is_empty() {
                    return Ok(JsonValue::Null);
                }
                if method != HttpMethod::Get {
                    return match JsonValue::parse(text) {
                        Ok(val) => Ok(val),
                        Err(_) => Ok(JsonValue::Null),
                    };
                }
                return JsonValue::parse(text);
            }

            let text = resp.as_str().unwrap_or("");
            let (msg, _) = parser::parse_api_error(text);
            return Err(Error::HttpStatus {
                status: resp.status,
                body: msg.unwrap_or_else(|| text.to_string()),
            });
        }
    }

    // ========================================================================
    // Identity
    // ========================================================================

    pub fn get_me(&self) -> Result<UserProfile> {
        let json = self.request_json(HttpMethod::Get, "/me", None)?;
        let profile = parser::parse_user_profile(&json);
        if !profile.id.is_empty() {
            self.set_active_account_id(Some(profile.id.clone()));
            if let Some(dir) = &self.cache_dir {
                let _ = account_cache::save_user_profile(dir, &profile.id, &profile);
            }
        }
        Ok(profile)
    }

    // ========================================================================
    // Persistent Account-Scoped Disk Cache Helpers
    // ========================================================================

    /// Pure disk-only read of the account-scoped `home.json` snapshot (never hits the network).
    pub fn load_cached_home_feed(&self, account_id: &str) -> Option<HomeFeed> {
        if !account_id.is_empty() {
            self.set_active_account_id(Some(account_id.to_string()));
        }
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_home_feed(dir, account_id)
    }

    pub fn load_cached_profile(&self, account_id: &str) -> Option<UserProfile> {
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_user_profile(dir, account_id)
    }

    pub fn save_cached_profile(&self, account_id: &str, profile: &UserProfile) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let _ = account_cache::save_user_profile(dir, account_id, profile);
        }
    }

    pub fn load_cached_playlists(&self, account_id: &str) -> Option<Vec<PlaylistSummary>> {
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_playlists(dir, account_id)
    }

    pub fn save_cached_playlists(&self, account_id: &str, playlists: &[PlaylistSummary]) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let _ = account_cache::save_playlists(dir, account_id, playlists);
        }
    }

    pub fn load_cached_albums(&self, account_id: &str) -> Option<Vec<AlbumSummary>> {
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_albums(dir, account_id)
    }

    pub fn save_cached_albums(&self, account_id: &str, albums: &[AlbumSummary]) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let _ = account_cache::save_albums(dir, account_id, albums);
        }
    }

    pub fn load_cached_artists(&self, account_id: &str) -> Option<Vec<ArtistSummary>> {
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_artists(dir, account_id)
    }

    pub fn save_cached_artists(&self, account_id: &str, artists: &[ArtistSummary]) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let _ = account_cache::save_artists(dir, account_id, artists);
        }
    }

    pub fn load_cached_shows(&self, account_id: &str) -> Option<Vec<ShowSummary>> {
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_shows(dir, account_id)
    }

    pub fn save_cached_shows(&self, account_id: &str, shows: &[ShowSummary]) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let _ = account_cache::save_shows(dir, account_id, shows);
        }
    }

    pub fn load_cached_liked_tracks(&self, account_id: &str) -> Option<Vec<Track>> {
        let dir = self.cache_dir.as_deref()?;
        account_cache::load_liked_tracks(dir, account_id)
    }

    pub fn save_cached_liked_tracks(&self, account_id: &str, tracks: &[Track]) {
        if let Some(dir) = self.cache_dir.as_deref() {
            let _ = account_cache::save_liked_tracks(dir, account_id, tracks);
        }
    }

    // ========================================================================
    // Home Recommendations + Single-Flight Coalescing + Account Disk Cache
    // ========================================================================

    /// Hydrates `home_cache` from the persistent account-scoped disk cache when cold,
    /// returning the verified snapshot immediately (Spotifast instant-startup pattern).
    /// Falls back to a single-flight network `fetch_home_feed()` when no valid disk snapshot exists.
    pub fn fetch_home_feed_cached_disk(&self, account_id: &str) -> Result<HomeFeed> {
        if !account_id.is_empty() {
            self.set_active_account_id(Some(account_id.to_string()));
        }
        let start_gen = self.tokens.generation();
        let now = now_epoch_secs();

        // Fast path: check in-memory cache first.
        {
            let guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.cached.as_ref() {
                if entry.generation == start_gen {
                    let age = now.saturating_sub(entry.feed.fetched_epoch_secs);
                    if age < HOME_CACHE_TTL_SECS {
                        return Ok(entry.feed.clone());
                    }
                }
            }
        }

        // Cold in-memory cache: attempt to hydrate from verified account-scoped disk snapshot.
        if let Some(dir) = self.cache_dir.as_deref() {
            if let Some(disk_feed) = account_cache::load_home_feed(dir, account_id) {
                if self.tokens.generation() == start_gen {
                    let mut guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.cached.as_ref().map_or(true, |e| e.generation != start_gen) {
                        guard.cached = Some(CachedHome {
                            generation: start_gen,
                            feed: disk_feed.clone(),
                        });
                    }
                    return Ok(disk_feed);
                }
            }
        }

        self.fetch_home_feed_force(false)
    }

    /// Fetches the personalized Home feed, serving a 10-minute in-memory cache,
    /// coalescing concurrent cold/expired requests via single-flight `Condvar`,
    /// and falling back to stale cached data if a refresh fails.
    pub fn fetch_home_feed(&self) -> Result<HomeFeed> {
        self.fetch_home_feed_force(false)
    }

    pub fn fetch_home_feed_force(&self, force_refresh: bool) -> Result<HomeFeed> {
        let mut waited = false;
        let (start_gen, now, stale_fallback) = {
            let mut guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
            while guard.in_flight {
                waited = true;
                guard = self.home_cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            let start_gen = self.tokens.generation();
            let now = now_epoch_secs();
            let stale_fallback = match guard.cached.as_ref() {
                Some(entry) if entry.generation == start_gen => {
                    let age = now.saturating_sub(entry.feed.fetched_epoch_secs);
                    if (!force_refresh && age < HOME_CACHE_TTL_SECS)
                        || (waited && age < HOME_CACHE_TTL_SECS)
                    {
                        return Ok(entry.feed.clone());
                    }
                    Some(entry.feed.clone())
                }
                _ => None,
            };
            guard.in_flight = true;
            (start_gen, now, stale_fallback)
        };

        // RAII guard ensures `in_flight` is cleared and all waiters are notified even on panic.
        let mut flight_guard = HomeInFlightGuard {
            state: &self.home_cache,
            cvar: &self.home_cvar,
            active: true,
        };

        match self.build_home_feed(now) {
            Ok(feed) => {
                // Re-check account generation AFTER network calls so an account switch or
                // sign_out() mid-fetch NEVER poisons the new account's home_cache.
                if self.tokens.generation() != start_gen {
                    return Err(Error::SignInExpired);
                }
                let account_id = {
                    let mut guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
                    guard.cached = Some(CachedHome {
                        generation: start_gen,
                        feed: feed.clone(),
                    });
                    guard.in_flight = false;
                    flight_guard.disarm();
                    self.home_cvar.notify_all();
                    guard.active_account_id.clone()
                };
                if let (Some(dir), Some(aid)) = (self.cache_dir.as_deref(), account_id.as_deref()) {
                    let _ = account_cache::save_home_feed(dir, aid, &feed);
                }
                Ok(feed)
            }
            Err(err) => {
                drop(flight_guard);
                if self.tokens.generation() != start_gen || err == Error::SignInExpired {
                    return Err(Error::SignInExpired);
                }
                if let Some(stale) = stale_fallback {
                    return Ok(stale);
                }
                Err(err)
            }
        }
    }

    fn build_home_feed(&self, now_epoch: u64) -> Result<HomeFeed> {
        // Fetch all 6 independent Home endpoints concurrently over the pooled transport
        // using `std::thread::scope` (stabilized in rustc 1.63.0, zero extra dependencies).
        let (recent_res, top_tracks_res, top_artists_res, playlists_res, liked_res, albums_res) =
            thread::scope(|s| {
                let h_recent = s.spawn(|| {
                    self.request_json(
                        HttpMethod::Get,
                        "/me/player/recently-played?limit=20",
                        None,
                    )
                    .map(|json| parse_recently_played(&json))
                });
                let h_top_tracks = s.spawn(|| {
                    self.request_json(
                        HttpMethod::Get,
                        "/me/top/tracks?limit=20&time_range=short_term",
                        None,
                    )
                    .map(|json| parse_items_array(&json, parser::parse_track))
                });
                let h_top_artists = s.spawn(|| {
                    self.request_json(
                        HttpMethod::Get,
                        "/me/top/artists?limit=20&time_range=short_term",
                        None,
                    )
                    .map(|json| parse_items_array(&json, parser::parse_artist_summary))
                });
                let h_liked = s.spawn(|| self.fetch_liked_songs(20, 0).map(|p| p.items));
                let h_albums = s.spawn(|| self.fetch_saved_albums(20, 0).map(|p| p.items));

                // Run playlists (up to 2 pages) on the calling thread while the 5 workers run.
                let mut pl_any = false;
                let mut pl_err: Option<Error> = None;
                let mut made_for_you: Vec<PlaylistSummary> = Vec::new();
                let mut top_mixes: Vec<PlaylistSummary> = Vec::new();
                let mut user_playlists: Vec<PlaylistSummary> = Vec::new();
                let mut seen_pl_ids: HashSet<String> = HashSet::new();

                for page_idx in 0..2u32 {
                    let offset = page_idx * 20;
                    match self.fetch_playlists(20, offset) {
                        Ok(page) => {
                            pl_any = true;
                            let has_more = page.next.is_some()
                                || (page.items.len() == 20 && page.total > offset + 20);
                            for pl in page.items {
                                if pl.uri == UNSUPPORTED_DJ_URI
                                    || !seen_pl_ids.insert(pl.id.clone())
                                {
                                    continue;
                                }
                                if is_made_for_you_playlist(&pl) {
                                    made_for_you.push(pl);
                                } else if is_top_mix_playlist(&pl) {
                                    top_mixes.push(pl);
                                } else {
                                    user_playlists.push(pl);
                                }
                            }
                            if !has_more {
                                break;
                            }
                        }
                        Err(e) => {
                            pl_err = Some(e);
                            break;
                        }
                    }
                }

                let recent = h_recent
                    .join()
                    .unwrap_or_else(|_| Err(Error::Network("home recent worker panicked".into())));
                let top_tracks = h_top_tracks.join().unwrap_or_else(|_| {
                    Err(Error::Network("home top_tracks worker panicked".into()))
                });
                let top_artists = h_top_artists.join().unwrap_or_else(|_| {
                    Err(Error::Network("home top_artists worker panicked".into()))
                });
                let liked = h_liked
                    .join()
                    .unwrap_or_else(|_| Err(Error::Network("home liked worker panicked".into())));
                let albums = h_albums
                    .join()
                    .unwrap_or_else(|_| Err(Error::Network("home albums worker panicked".into())));

                (
                    recent,
                    top_tracks,
                    top_artists,
                    (pl_any, pl_err, made_for_you, top_mixes, user_playlists),
                    liked,
                    albums,
                )
            });

        let mut any_success = false;
        let mut last_err: Option<Error> = None;

        let recent_tracks = match recent_res {
            Ok(v) => {
                any_success = true;
                v
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        let top_tracks = match top_tracks_res {
            Ok(v) => {
                any_success = true;
                v
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        let top_artists = match top_artists_res {
            Ok(v) => {
                any_success = true;
                v
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        let (pl_any, pl_err, made_for_you, top_mixes, user_playlists) = playlists_res;
        if pl_any {
            any_success = true;
        }
        if let Some(e) = pl_err {
            if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                return Err(e);
            }
            last_err = Some(e);
        }

        let liked_tracks = match liked_res {
            Ok(v) => {
                any_success = true;
                v
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        let saved_albums = match albums_res {
            Ok(v) => {
                any_success = true;
                v
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        if !any_success {
            return Err(last_err.unwrap_or_else(|| {
                Error::Network("All Home feed endpoints failed".into())
            }));
        }

        // Build shortcuts (up to 8): Liked Songs + Made for you + user playlists + saved albums + recent/liked tracks
        let mut shortcuts: Vec<ShortcutCard> = Vec::with_capacity(8);
        shortcuts.push(ShortcutCard {
            id: "liked_songs".into(),
            uri: "spotify:collection:tracks".into(),
            title: "Liked Songs".into(),
            subtitle: "Your library".into(),
            kind: ContentKind::LikedSongs,
            image_url: String::new(),
            accent_rgb: [80, 56, 160],
        });
        for pl in made_for_you.iter().take(3) {
            if shortcuts.len() >= 8 {
                break;
            }
            shortcuts.push(playlist_to_card(pl));
        }
        for pl in user_playlists.iter().take(3) {
            if shortcuts.len() >= 8 {
                break;
            }
            shortcuts.push(playlist_to_card(pl));
        }
        for al in saved_albums.iter().take(2) {
            if shortcuts.len() >= 8 {
                break;
            }
            shortcuts.push(album_to_card(al));
        }
        for t in recent_tracks.iter().chain(liked_tracks.iter()) {
            if shortcuts.len() >= 8 {
                break;
            }
            shortcuts.push(track_to_card(t));
        }

        let mut shelves: Vec<HomeShelf> = Vec::with_capacity(8);
        if !made_for_you.is_empty() {
            shelves.push(HomeShelf {
                id: "made_for_you".into(),
                title: "Made for you".into(),
                items: made_for_you.iter().map(playlist_to_card).collect(),
            });
        }
        if !top_mixes.is_empty() {
            shelves.push(HomeShelf {
                id: "your_top_mixes".into(),
                title: "Your top mixes".into(),
                items: top_mixes.iter().map(playlist_to_card).collect(),
            });
        }
        if !user_playlists.is_empty() {
            shelves.push(HomeShelf {
                id: "your_playlists".into(),
                title: "Your playlists".into(),
                items: user_playlists.iter().map(playlist_to_card).collect(),
            });
        }
        if !recent_tracks.is_empty() {
            shelves.push(HomeShelf {
                id: "recently_played".into(),
                title: "Recently played".into(),
                items: recent_tracks.iter().map(track_to_card).collect(),
            });
        }
        if !top_tracks.is_empty() {
            shelves.push(HomeShelf {
                id: "top_tracks".into(),
                title: "Top tracks".into(),
                items: top_tracks.iter().map(track_to_card).collect(),
            });
        }
        if !liked_tracks.is_empty() {
            shelves.push(HomeShelf {
                id: "liked_songs".into(),
                title: "Liked Songs".into(),
                items: liked_tracks.iter().map(track_to_card).collect(),
            });
        }
        if !saved_albums.is_empty() {
            shelves.push(HomeShelf {
                id: "saved_albums".into(),
                title: "Saved albums".into(),
                items: saved_albums.iter().map(album_to_card).collect(),
            });
        }
        if !top_artists.is_empty() {
            shelves.push(HomeShelf {
                id: "top_artists".into(),
                title: "Top artists".into(),
                items: top_artists.iter().map(artist_to_card).collect(),
            });
        }

        let hero = made_for_you
            .first()
            .map(playlist_to_card)
            .or_else(|| user_playlists.first().map(playlist_to_card))
            .or_else(|| top_tracks.first().map(track_to_card))
            .or_else(|| recent_tracks.first().map(track_to_card))
            .or_else(|| liked_tracks.first().map(track_to_card))
            .or_else(|| saved_albums.first().map(album_to_card));

        Ok(HomeFeed {
            hero,
            shortcuts,
            shelves,
            fetched_epoch_secs: now_epoch,
        })
    }

    // ========================================================================
    // Library — Liked Songs, Playlists, Albums, Artists, Shows, Episodes, Recents
    // ========================================================================

    fn build_ids_query_path(endpoint: &str, extra_query: Option<&str>, chunk: &[&str]) -> String {
        let extra_len = extra_query.map(|e| e.len() + 1).unwrap_or(0);
        let ids_est: usize = chunk.iter().map(|id| id.len() + 1).sum();
        let mut path = String::with_capacity(endpoint.len() + extra_len + 5 + ids_est);
        path.push_str(endpoint);
        path.push('?');
        if let Some(extra) = extra_query {
            path.push_str(extra);
            path.push('&');
        }
        path.push_str("ids=");
        for (i, id) in chunk.iter().enumerate() {
            if i > 0 {
                path.push(',');
            }
            url_encode_into(id, &mut path);
        }
        path
    }

    fn check_saved_ids(
        &self,
        endpoint: &str,
        extra_query: Option<&str>,
        ids: &[&str],
        chunk_size: usize,
    ) -> Result<Vec<bool>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let step = chunk_size.max(1);
        let mut results = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(step) {
            let path = Self::build_ids_query_path(endpoint, extra_query, chunk);
            let json = self.request_json(HttpMethod::Get, &path, None)?;
            let mut batch = parser::parse_bool_array(&json);
            batch.resize(chunk.len(), false);
            results.extend(batch);
        }
        Ok(results)
    }

    fn mutate_saved_ids(
        &self,
        method: HttpMethod,
        endpoint: &str,
        extra_query: Option<&str>,
        ids: &[&str],
        chunk_size: usize,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let step = chunk_size.max(1);
        for chunk in ids.chunks(step) {
            let path = Self::build_ids_query_path(endpoint, extra_query, chunk);
            self.request_json(method, &path, None)?;
        }
        Ok(())
    }

    // ---- Liked Songs (`/me/tracks`) ----------------------------------------

    fn fetch_liked_songs_inner(
        &self,
        limit: u32,
        offset: u32,
        fail_fast_429: bool,
    ) -> Result<PagedItems<Track>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/tracks?limit={}&offset={}", lim, offset);
        let json = self.request_json_mode(HttpMethod::Get, &path, None, fail_fast_429)?;
        Ok(parse_paged(&json, |entry| {
            let mut track = entry
                .get("track")
                .or_else(|| entry.get("item"))
                .and_then(parser::parse_track)?;
            track.liked = true;
            Some(track)
        }))
    }

    pub fn fetch_liked_songs(&self, limit: u32, offset: u32) -> Result<PagedItems<Track>> {
        self.fetch_liked_songs_inner(limit, offset, false)
    }

    /// Fail-fast background variant of [`Self::fetch_liked_songs`]: never sleeps or poisons
    /// shared `cooldown_until` on HTTP 429.
    pub fn fetch_liked_songs_bg(&self, limit: u32, offset: u32) -> Result<PagedItems<Track>> {
        self.fetch_liked_songs_inner(limit, offset, true)
    }

    fn build_library_uris_path(endpoint: &str, kind: &str, ids: &[&str]) -> String {
        let mut path = String::with_capacity(endpoint.len() + 6 + ids.len() * (14 + kind.len() + 24));
        path.push_str(endpoint);
        path.push_str("?uris=");
        for (idx, raw) in ids.iter().enumerate() {
            if idx > 0 {
                path.push(',');
            }
            if raw.starts_with("spotify:") {
                url_encode_into(raw, &mut path);
            } else {
                path.push_str("spotify%3A");
                url_encode_into(kind, &mut path);
                path.push_str("%3A");
                url_encode_into(raw, &mut path);
            }
        }
        path
    }

    /// Unified Spotify 2026 `/me/library/contains?uris=...` checker (matching Spotifast)
    /// with sticky fallback to legacy `/me/<type>/contains` on HTTP 400/404 so subsequent
    /// chunks do not repeat doomed `/me/library/contains` round-trips.
    fn check_library_uris_or_legacy(
        &self,
        kind: &str,
        legacy_endpoint: &str,
        legacy_extra: Option<&str>,
        ids: &[&str],
        lib_chunk: usize,
        legacy_chunk: usize,
    ) -> Result<Vec<bool>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let step = lib_chunk.max(1);
        let mut results = Vec::with_capacity(ids.len());
        let mut use_legacy = false;
        for chunk in ids.chunks(step) {
            if use_legacy {
                let legacy = self.check_saved_ids(legacy_endpoint, legacy_extra, chunk, legacy_chunk)?;
                results.extend(legacy);
                continue;
            }
            let lib_path = Self::build_library_uris_path("/me/library/contains", kind, chunk);
            match self.request_json(HttpMethod::Get, &lib_path, None) {
                Ok(json) => {
                    let mut batch = parser::parse_bool_array(&json);
                    batch.resize(chunk.len(), false);
                    results.extend(batch);
                }
                Err(Error::HttpStatus { status: 400 | 404, .. }) => {
                    use_legacy = true;
                    let legacy = self.check_saved_ids(legacy_endpoint, legacy_extra, chunk, legacy_chunk)?;
                    results.extend(legacy);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(results)
    }

    /// Unified Spotify 2026 `/me/library?uris=...` mutator (matching Spotifast)
    /// with sticky fallback to legacy `/me/<type>` on HTTP 400/404.
    fn mutate_library_uris_or_legacy(
        &self,
        method: HttpMethod,
        kind: &str,
        legacy_endpoint: &str,
        legacy_extra: Option<&str>,
        ids: &[&str],
        lib_chunk: usize,
        legacy_chunk: usize,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let step = lib_chunk.max(1);
        let mut use_legacy = false;
        for chunk in ids.chunks(step) {
            if use_legacy {
                self.mutate_saved_ids(method, legacy_endpoint, legacy_extra, chunk, legacy_chunk)?;
                continue;
            }
            let lib_path = Self::build_library_uris_path("/me/library", kind, chunk);
            match self.request_json(method, &lib_path, None) {
                Ok(_) => {}
                Err(Error::HttpStatus { status: 400 | 404, .. }) => {
                    use_legacy = true;
                    self.mutate_saved_ids(method, legacy_endpoint, legacy_extra, chunk, legacy_chunk)?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn check_saved_tracks(&self, track_ids: &[&str]) -> Result<Vec<bool>> {
        self.check_library_uris_or_legacy(
            "track",
            "/me/tracks/contains",
            None,
            track_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn save_tracks(&self, track_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Put,
            "track",
            "/me/tracks",
            None,
            track_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn remove_saved_tracks(&self, track_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Delete,
            "track",
            "/me/tracks",
            None,
            track_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn set_track_liked(&self, track_id: &str, liked: bool) -> Result<()> {
        if liked {
            self.save_tracks(&[track_id])
        } else {
            self.remove_saved_tracks(&[track_id])
        }
    }

    // ---- Playlists (`/me/playlists`, `/playlists/{id}`) --------------------

    pub fn fetch_playlists(&self, limit: u32, offset: u32) -> Result<PagedItems<PlaylistSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/playlists?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_playlist_summary))
    }

    pub fn fetch_playlist(&self, playlist_id: &str) -> Result<PlaylistSummary> {
        let path = format!("/playlists/{}", url_encode(playlist_id));
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        parser::parse_playlist_summary(&json)
            .ok_or_else(|| Error::Decode("Playlist response missing id/name".into()))
    }

    fn fetch_playlist_tracks_json_mode(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
        fail_fast_429: bool,
    ) -> Result<JsonValue> {
        let lim = limit.max(1).min(100);
        let encoded_id = url_encode(playlist_id);
        let items_path = format!(
            "/playlists/{}/items?limit={}&offset={}&additional_types=track,episode",
            encoded_id, lim, offset
        );
        match self.request_json_mode(HttpMethod::Get, &items_path, None, fail_fast_429) {
            Ok(json) => Ok(json),
            Err(Error::HttpStatus { status: 404, .. }) => {
                let legacy_path = format!(
                    "/playlists/{}/tracks?limit={}&offset={}&additional_types=track,episode",
                    encoded_id, lim, offset
                );
                self.request_json_mode(HttpMethod::Get, &legacy_path, None, fail_fast_429)
            }
            Err(err) => Err(err),
        }
    }

    fn fetch_playlist_tracks_json(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<JsonValue> {
        self.fetch_playlist_tracks_json_mode(playlist_id, limit, offset, false)
    }

    pub fn fetch_playlist_tracks(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        let json = self.fetch_playlist_tracks_json(playlist_id, limit, offset)?;
        Ok(parse_paged(&json, parser::parse_playlist_track_item))
    }

    /// Alias for [`Self::fetch_playlist_tracks`] used by playlist drill-down views.
    pub fn get_playlist_tracks(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        self.fetch_playlist_tracks(playlist_id, limit, offset)
    }

    /// Fail-fast background variant of [`Self::get_playlist_tracks`]: never sleeps or poisons
    /// shared `cooldown_until` on HTTP 429.
    pub fn get_playlist_tracks_bg(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        let json = self.fetch_playlist_tracks_json_mode(playlist_id, limit, offset, true)?;
        Ok(parse_paged(&json, parser::parse_playlist_track_item))
    }

    /// Fetches playlist tracks while preserving each row's true 0-based `position` in the
    /// playlist (`offset + raw_index`) BEFORE filtering `null` or unparseable rows.
    pub fn fetch_playlist_tracks_positioned(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<PositionedItem<Track>>> {
        let json = self.fetch_playlist_tracks_json(playlist_id, limit, offset)?;
        let resp_offset = json
            .get("offset")
            .and_then(JsonValue::as_u64)
            .map(|n| n.min(u32::MAX as u64) as u32)
            .unwrap_or(offset);
        let items = parser::parse_playlist_tracks_positioned(&json, resp_offset as usize);
        let total = json
            .get("total")
            .and_then(JsonValue::as_u64)
            .map(|n| n.min(u32::MAX as u64) as u32)
            .unwrap_or(items.len() as u32);
        let resp_limit = json
            .get("limit")
            .and_then(JsonValue::as_u64)
            .map(|n| n.min(u32::MAX as u64) as u32)
            .unwrap_or(items.len() as u32);
        let next = json
            .get("next")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        Ok(PagedItems {
            items,
            total,
            next,
            offset: resp_offset,
            limit: resp_limit,
        })
    }

    /// Adds a track (or episode) URI to a playlist (`POST /playlists/{id}/tracks`).
    pub fn add_track_to_playlist(&self, playlist_id: &str, track_uri: &str) -> Result<()> {
        let path = format!("/playlists/{}/tracks", url_encode(playlist_id));
        let body = JsonValue::object(vec![(
            "uris",
            JsonValue::Array(vec![JsonValue::String(track_uri.to_string())]),
        )]);
        self.request_json(HttpMethod::Post, &path, Some(&body))?;
        Ok(())
    }

    /// Removes all occurrences of a track (or episode) URI from a playlist (`DELETE /playlists/{id}/tracks`).
    pub fn remove_track_from_playlist(&self, playlist_id: &str, track_uri: &str) -> Result<()> {
        let path = format!("/playlists/{}/tracks", url_encode(playlist_id));
        let body = JsonValue::object(vec![(
            "tracks",
            JsonValue::Array(vec![JsonValue::object(vec![(
                "uri",
                JsonValue::String(track_uri.to_string()),
            )])]),
        )]);
        self.request_json(HttpMethod::Delete, &path, Some(&body))?;
        Ok(())
    }

    // ---- Saved Albums (`/me/albums`, `/albums/{id}`) -----------------------

    pub fn fetch_saved_albums(&self, limit: u32, offset: u32) -> Result<PagedItems<AlbumSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/albums?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, |entry| {
            entry.get("album").and_then(parser::parse_album_summary)
        }))
    }

    fn fetch_album_mode(&self, album_id: &str, fail_fast_429: bool) -> Result<AlbumSummary> {
        let path = format!("/albums/{}", url_encode(album_id));
        let json = self.request_json_mode(HttpMethod::Get, &path, None, fail_fast_429)?;
        parser::parse_album_summary(&json)
            .ok_or_else(|| Error::Decode("Album response missing id/name".into()))
    }

    pub fn fetch_album(&self, album_id: &str) -> Result<AlbumSummary> {
        self.fetch_album_mode(album_id, false)
    }

    fn fetch_album_tracks_mode(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
        fail_fast_429: bool,
    ) -> Result<PagedItems<Track>> {
        let lim = limit.max(1).min(50);
        let path = format!(
            "/albums/{}/tracks?limit={}&offset={}",
            url_encode(album_id),
            lim,
            offset
        );
        let json = self.request_json_mode(HttpMethod::Get, &path, None, fail_fast_429)?;
        Ok(parse_paged(&json, parser::parse_track))
    }

    pub fn fetch_album_tracks(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        self.fetch_album_tracks_mode(album_id, limit, offset, false)
    }

    /// Fail-fast background variant of [`Self::fetch_album_tracks`]: never sleeps or poisons
    /// shared `cooldown_until` on HTTP 429.
    pub fn fetch_album_tracks_bg(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        self.fetch_album_tracks_mode(album_id, limit, offset, true)
    }

    fn get_album_tracks_mode(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
        fail_fast_429: bool,
    ) -> Result<PagedItems<Track>> {
        let mut page = self.fetch_album_tracks_mode(album_id, limit, offset, fail_fast_429)?;
        let needs_album_meta = page
            .items
            .iter()
            .any(|t| t.album.images.is_empty() || t.album.id.is_empty());
        if needs_album_meta {
            if let Ok(album) = self.fetch_album_mode(album_id, fail_fast_429) {
                for track in &mut page.items {
                    if track.album.images.is_empty() || track.album.id.is_empty() {
                        track.album = album.clone();
                    }
                }
            }
        }
        Ok(page)
    }

    /// Fetches album tracks and enriches simplified track items with the parent album's
    /// metadata and cover art URL (since `/albums/{id}/tracks` omits `album.images`).
    pub fn get_album_tracks(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        self.get_album_tracks_mode(album_id, limit, offset, false)
    }

    /// Fail-fast background variant of [`Self::get_album_tracks`]: never sleeps or poisons
    /// shared `cooldown_until` on HTTP 429.
    pub fn get_album_tracks_bg(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        self.get_album_tracks_mode(album_id, limit, offset, true)
    }

    pub fn check_saved_albums(&self, album_ids: &[&str]) -> Result<Vec<bool>> {
        self.check_library_uris_or_legacy(
            "album",
            "/me/albums/contains",
            None,
            album_ids,
            MAX_ALBUM_BATCH_IDS,
            MAX_ALBUM_BATCH_IDS,
        )
    }

    pub fn save_albums(&self, album_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Put,
            "album",
            "/me/albums",
            None,
            album_ids,
            MAX_ALBUM_BATCH_IDS,
            MAX_ALBUM_BATCH_IDS,
        )
    }

    pub fn remove_saved_albums(&self, album_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Delete,
            "album",
            "/me/albums",
            None,
            album_ids,
            MAX_ALBUM_BATCH_IDS,
            MAX_ALBUM_BATCH_IDS,
        )
    }

    // ---- Followed Artists & Artist Catalog (`/me/following`, `/artists/{id}`) ----

    pub fn fetch_followed_artists(&self, limit: u32) -> Result<Vec<ArtistSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/following?type=artist&limit={}", lim);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        match json.get("artists") {
            Some(obj) => Ok(parse_items_array(obj, parser::parse_artist_summary)),
            None => Ok(Vec::new()),
        }
    }

    /// Cursor-paginated followed artists (`GET /me/following?type=artist&limit=...&after=...`).
    pub fn fetch_followed_artists_page(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<CursorPagedItems<ArtistProfile>> {
        let lim = limit.max(1).min(50);
        let path = QueryBuilder::new()
            .param("type", "artist")
            .param("limit", lim.to_string())
            .param_opt("after", after)
            .build_url("/me/following");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        match json.get("artists") {
            Some(obj) => Ok(parse_cursor_paged(obj, parser::parse_artist_profile)),
            None => Ok(CursorPagedItems::default()),
        }
    }

    pub fn fetch_artist(&self, artist_id: &str) -> Result<ArtistProfile> {
        let path = format!("/artists/{}", url_encode(artist_id));
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        parser::parse_artist_profile(&json)
            .ok_or_else(|| Error::Decode("Artist response missing id/name".into()))
    }

    /// Alias for [`Self::fetch_artist`] (`GET /artists/{id}`).
    pub fn get_artist(&self, artist_id: &str) -> Result<ArtistProfile> {
        self.fetch_artist(artist_id)
    }

    pub fn fetch_artist_top_tracks(&self, artist_id: &str) -> Result<Vec<Track>> {
        let encoded_id = url_encode(artist_id);
        let path_with_market = format!("/artists/{}/top-tracks?market=from_token", encoded_id);
        let json = match self.request_json(HttpMethod::Get, &path_with_market, None) {
            Ok(j) => j,
            Err(Error::HttpStatus { status: 400, .. }) => {
                let fallback_path = format!("/artists/{}/top-tracks", encoded_id);
                self.request_json(HttpMethod::Get, &fallback_path, None)?
            }
            Err(e) => return Err(e),
        };
        Ok(parse_tracks_array(json.get("tracks")))
    }

    /// Alias for [`Self::fetch_artist_top_tracks`] (`GET /artists/{id}/top-tracks`).
    pub fn get_artist_top_tracks(&self, artist_id: &str) -> Result<Vec<Track>> {
        self.fetch_artist_top_tracks(artist_id)
    }

    pub fn fetch_artist_albums(
        &self,
        artist_id: &str,
        include_groups: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<AlbumSummary>> {
        let lim = limit.max(1).min(50);
        let path = QueryBuilder::new()
            .param_opt("include_groups", include_groups)
            .param("limit", lim.to_string())
            .param("offset", offset.to_string())
            .build_url(&format!("/artists/{}/albums", url_encode(artist_id)));
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_album_summary))
    }

    /// Fetches an artist's albums for `include_groups` (e.g. `"album"`, `"single"`, `"appears_on"`)
    /// and deduplicates regional/deluxe re-issues by normalized lowercase album name.
    pub fn get_artist_albums(
        &self,
        artist_id: &str,
        include_groups: &str,
        limit: u32,
    ) -> Result<Vec<AlbumSummary>> {
        let groups = if include_groups.trim().is_empty() {
            None
        } else {
            Some(include_groups)
        };
        let page = self.fetch_artist_albums(artist_id, groups, limit, 0)?;
        let mut seen: HashSet<String> = HashSet::with_capacity(page.items.len());
        let mut deduped = Vec::with_capacity(page.items.len());
        for album in page.items {
            let key = album.name.trim().to_lowercase();
            if key.is_empty() || seen.insert(key) {
                deduped.push(album);
            }
        }
        Ok(deduped)
    }

    /// Fetches related artists (`GET /artists/{id}/related-artists`), returning `Ok(Vec::new())`
    /// gracefully on HTTP 403/404 (deprecated for some Spotify app tiers).
    pub fn get_related_artists(&self, artist_id: &str) -> Result<Vec<ArtistProfile>> {
        let path = format!("/artists/{}/related-artists", url_encode(artist_id));
        match self.request_json(HttpMethod::Get, &path, None) {
            Ok(json) => {
                let items = json
                    .get("artists")
                    .and_then(JsonValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(parser::parse_artist_profile)
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(items)
            }
            Err(Error::HttpStatus { status: 403 | 404, .. }) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    pub fn check_following_artists(&self, artist_ids: &[&str]) -> Result<Vec<bool>> {
        self.check_library_uris_or_legacy(
            "artist",
            "/me/following/contains",
            Some("type=artist"),
            artist_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn is_following_artist(&self, artist_id: &str) -> Result<bool> {
        let res = self.check_following_artists(&[artist_id])?;
        Ok(res.first().copied().unwrap_or(false))
    }

    pub fn follow_artists(&self, artist_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Put,
            "artist",
            "/me/following",
            Some("type=artist"),
            artist_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn unfollow_artists(&self, artist_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Delete,
            "artist",
            "/me/following",
            Some("type=artist"),
            artist_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn set_following_artist(&self, artist_id: &str, follow: bool) -> Result<()> {
        let res = if follow {
            self.follow_artists(&[artist_id])
        } else {
            self.unfollow_artists(&[artist_id])
        };
        if res.is_ok() {
            let mut cache = self.artist_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.iter_mut().find(|e| e.artist_id == artist_id) {
                entry.page.is_following = follow;
            }
        }
        res
    }

    /// Aggregates a complete [`ArtistPage`] (profile, top tracks, albums/singles/appears_on
    /// split by `album_group` / `album_type` and deduplicated by normalized lowercase name,
    /// related artists, and follow state). Cached in-memory for 15 minutes per account generation.
    pub fn fetch_artist_page(&self, artist_id: &str) -> Result<ArtistPage> {
        let cur_gen = self.tokens.generation();
        {
            let cache = self.artist_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.iter().find(|e| {
                e.artist_id == artist_id
                    && e.generation == cur_gen
                    && e.fetched_at.elapsed().as_secs() < ARTIST_PAGE_TTL_SECS
            }) {
                return Ok(entry.page.clone());
            }
        }
        let artist = self.get_artist(artist_id)?;
        let top_tracks = self.get_artist_top_tracks(artist_id).unwrap_or_default();

        let mut albums: Vec<AlbumSummary> = Vec::new();
        let mut singles: Vec<AlbumSummary> = Vec::new();
        let mut appears_on: Vec<AlbumSummary> = Vec::new();
        let albums_path = QueryBuilder::new()
            .param("include_groups", "album,single,appears_on")
            .param("limit", "50")
            .build_url(&format!("/artists/{}/albums", url_encode(artist_id)));
        if let Ok(json) = self.request_json(HttpMethod::Get, &albums_path, None) {
            if let Some(items) = json.get("items").and_then(JsonValue::as_array) {
                let mut seen_albums: HashSet<String> = HashSet::new();
                let mut seen_singles: HashSet<String> = HashSet::new();
                let mut seen_appears: HashSet<String> = HashSet::new();
                for entry in items {
                    let group = entry
                        .get("album_group")
                        .and_then(JsonValue::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| entry.get("album_type").and_then(JsonValue::as_str))
                        .unwrap_or("album");
                    let album = match parser::parse_album_summary(entry) {
                        Some(a) => a,
                        None => continue,
                    };
                    let key = album.name.trim().to_lowercase();
                    match group {
                        "single" => {
                            if key.is_empty() || seen_singles.insert(key) {
                                singles.push(album);
                            }
                        }
                        "appears_on" | "compilation" => {
                            if key.is_empty() || seen_appears.insert(key) {
                                appears_on.push(album);
                            }
                        }
                        _ => {
                            if key.is_empty() || seen_albums.insert(key) {
                                albums.push(album);
                            }
                        }
                    }
                }
            }
        }

        let related_artists = self.get_related_artists(artist_id).unwrap_or_default();
        let is_following = self.is_following_artist(artist_id).unwrap_or(false);

        let page = ArtistPage {
            artist,
            top_tracks,
            albums,
            singles,
            appears_on,
            related_artists,
            is_following,
        };
        {
            let mut cache = self.artist_cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|e| e.artist_id != artist_id && e.generation == cur_gen);
            if cache.len() >= ARTIST_PAGE_CACHE_CAP {
                cache.remove(0);
            }
            cache.push(CachedArtistEntry {
                artist_id: artist_id.to_string(),
                generation: cur_gen,
                fetched_at: Instant::now(),
                page: page.clone(),
            });
        }
        Ok(page)
    }

    // ---- Saved Shows & Episodes (`/me/shows`, `/me/episodes`, `/shows/{id}`) ----

    pub fn fetch_saved_shows(&self, limit: u32, offset: u32) -> Result<PagedItems<ShowSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/shows?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, |entry| {
            entry.get("show").and_then(parser::parse_show_summary)
        }))
    }

    pub fn fetch_show(&self, show_id: &str) -> Result<ShowSummary> {
        let path = format!("/shows/{}", url_encode(show_id));
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        parser::parse_show_summary(&json)
            .ok_or_else(|| Error::Decode("Show response missing id/name".into()))
    }

    pub fn fetch_show_episodes(
        &self,
        show_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<EpisodeSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!(
            "/shows/{}/episodes?limit={}&offset={}",
            url_encode(show_id),
            lim,
            offset
        );
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_episode_summary))
    }

    pub fn fetch_saved_episodes(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<EpisodeSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/episodes?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, |entry| {
            entry.get("episode").and_then(parser::parse_episode_summary)
        }))
    }

    pub fn check_saved_shows(&self, show_ids: &[&str]) -> Result<Vec<bool>> {
        self.check_library_uris_or_legacy(
            "show",
            "/me/shows/contains",
            None,
            show_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn save_shows(&self, show_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Put,
            "show",
            "/me/shows",
            None,
            show_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn remove_saved_shows(&self, show_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Delete,
            "show",
            "/me/shows",
            None,
            show_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn check_saved_episodes(&self, episode_ids: &[&str]) -> Result<Vec<bool>> {
        self.check_library_uris_or_legacy(
            "episode",
            "/me/episodes/contains",
            None,
            episode_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn save_episodes(&self, episode_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Put,
            "episode",
            "/me/episodes",
            None,
            episode_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    pub fn remove_saved_episodes(&self, episode_ids: &[&str]) -> Result<()> {
        self.mutate_library_uris_or_legacy(
            HttpMethod::Delete,
            "episode",
            "/me/episodes",
            None,
            episode_ids,
            40,
            MAX_LIBRARY_BATCH_IDS,
        )
    }

    // ---- Recently Played, Top Items & Recommendations ----------------------

    /// Fetches cursor-paginated recently played tracks (`/me/player/recently-played`).
    pub fn fetch_recently_played(
        &self,
        limit: u32,
        after: Option<&str>,
        before: Option<&str>,
    ) -> Result<CursorPagedItems<PlayHistoryEntry>> {
        let lim = limit.max(1).min(50);
        let path = QueryBuilder::new()
            .param("limit", lim.to_string())
            .param_opt("after", after)
            .param_opt("before", before)
            .build_url("/me/player/recently-played");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_cursor_paged(&json, parser::parse_play_history_entry))
    }

    pub fn fetch_top_tracks(
        &self,
        time_range: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        let lim = limit.max(1).min(50);
        let path = QueryBuilder::new()
            .param("time_range", time_range)
            .param("limit", lim.to_string())
            .param("offset", offset.to_string())
            .build_url("/me/top/tracks");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_track))
    }

    pub fn fetch_top_artists(
        &self,
        time_range: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<ArtistProfile>> {
        let lim = limit.max(1).min(50);
        let path = QueryBuilder::new()
            .param("time_range", time_range)
            .param("limit", lim.to_string())
            .param("offset", offset.to_string())
            .build_url("/me/top/artists");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_artist_profile))
    }

    pub fn fetch_recommendations(
        &self,
        seed_tracks: &[&str],
        seed_artists: &[&str],
        limit: u32,
    ) -> Result<Vec<Track>> {
        if seed_tracks.is_empty() && seed_artists.is_empty() {
            return Err(Error::InvalidInput(
                "At least one seed track or seed artist is required".into(),
            ));
        }
        let lim = limit.max(1).min(100);
        let mut qb = QueryBuilder::new().param("limit", lim.to_string());
        if !seed_tracks.is_empty() {
            qb = qb.param("seed_tracks", seed_tracks.join(","));
        }
        if !seed_artists.is_empty() {
            qb = qb.param("seed_artists", seed_artists.join(","));
        }
        let path = qb.build_url("/recommendations");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_tracks_array(json.get("tracks")))
    }

    // ========================================================================
    // Search (All 6 Types, Pagination, Filter, UTF-8/Cyrillic, Generation Guard)
    // ========================================================================

    /// Executes a Spotify search returning compact [`SearchResults`].
    /// Passing `limit == 0` uses the Spotify Dev Mode default (`10`), while explicit
    /// caller limits are clamped to `1..=50`. Empty `types` queries all 6 Spotify categories.
    pub fn search(
        &self,
        query: &str,
        types: &[&str],
        limit: u32,
        offset: u32,
    ) -> Result<SearchResults> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(SearchResults::default());
        }
        let lim = if limit == 0 {
            DEFAULT_DEV_SEARCH_LIMIT
        } else {
            limit.min(50)
        };
        let clamped_offset = offset.min(MAX_SEARCH_OFFSET);
        let type_str = if types.is_empty() {
            "track,artist,album,playlist,show,episode".to_string()
        } else {
            types.join(",")
        };
        let path = QueryBuilder::new()
            .param("q", trimmed)
            .param("type", type_str)
            .param("limit", lim.to_string())
            .param("offset", clamped_offset.to_string())
            .build_url("/search");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parser::parse_search_results(trimmed, &json))
    }

    /// Executes a search bound to a [`SearchGeneration`] ticket, returning `Ok(None)`
    /// if the search was superseded or cancelled before/after the network call.
    pub fn search_with_generation(
        &self,
        gen: &SearchGeneration,
        ticket: u64,
        query: &str,
        types: &[&str],
        limit: u32,
        offset: u32,
    ) -> Result<Option<SearchResults>> {
        if !gen.is_current(ticket) {
            return Ok(None);
        }
        let res = self.search(query, types, limit, offset)?;
        if !gen.is_current(ticket) {
            return Ok(None);
        }
        Ok(Some(res))
    }

    /// Executes a full 6-category paginated search (`track,artist,album,playlist,show,episode`)
    /// filtered by [`SearchFilter`].
    pub fn search_full(
        &self,
        query: &str,
        filter: SearchFilter,
        limit: u32,
        offset: u32,
    ) -> Result<FullSearchResults> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(FullSearchResults::default());
        }
        let lim = if limit == 0 {
            DEFAULT_DEV_SEARCH_LIMIT
        } else {
            limit.min(50)
        };
        let clamped_offset = offset.min(MAX_SEARCH_OFFSET);
        let type_str = filter.as_spotify_types().join(",");
        let path = QueryBuilder::new()
            .param("q", trimmed)
            .param("type", type_str)
            .param("limit", lim.to_string())
            .param("offset", clamped_offset.to_string())
            .build_url("/search");
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parser::parse_full_search_results(trimmed, &json))
    }

    /// Executes [`Self::search_full`] guarded by a [`SearchGeneration`] ticket.
    pub fn search_full_with_generation(
        &self,
        gen: &SearchGeneration,
        ticket: u64,
        query: &str,
        filter: SearchFilter,
        limit: u32,
        offset: u32,
    ) -> Result<Option<FullSearchResults>> {
        if !gen.is_current(ticket) {
            return Ok(None);
        }
        let res = self.search_full(query, filter, limit, offset)?;
        if !gen.is_current(ticket) {
            return Ok(None);
        }
        Ok(Some(res))
    }

    /// Fetches the next page for a single-category [`SearchFilter`] if `current` has more results.
    pub fn search_next_page(
        &self,
        current: &FullSearchResults,
        filter: SearchFilter,
        limit: u32,
    ) -> Result<Option<FullSearchResults>> {
        let next_offset = match current.next_offset(filter) {
            Some(off) if off <= MAX_SEARCH_OFFSET => off,
            _ => return Ok(None),
        };
        let page = self.search_full(&current.query, filter, limit, next_offset)?;
        Ok(Some(page))
    }

    // ========================================================================
    // Track Radio (with automatic 404/403 fallback & fatal error propagation)
    // ========================================================================

    pub fn get_track(&self, track_id: &str) -> Result<Track> {
        let id = track_id.trim();
        if id.is_empty() {
            return Err(Error::InvalidInput("Track ID is empty".into()));
        }
        let path = format!("/tracks/{}", url_encode(id));
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        parser::parse_track(&json)
            .ok_or_else(|| Error::Decode("Invalid track payload".into()))
    }

    pub fn fetch_artist_radio(
        &self,
        artist_id: &str,
        artist_name: &str,
        image_url: &str,
    ) -> Result<RadioStation> {
        let id = artist_id.trim();
        if id.is_empty() {
            return Err(Error::InvalidInput("Seed artist ID is empty".into()));
        }
        let mut resolved_name = artist_name.trim().to_string();
        let mut resolved_img = image_url.trim().to_string();
        if resolved_name.is_empty() || resolved_img.is_empty() {
            if let Ok(profile) = self.get_artist(id) {
                if resolved_name.is_empty() && !profile.name.is_empty() {
                    resolved_name = profile.name.clone();
                }
                if resolved_img.is_empty() {
                    if let Some(u) = profile.best_image_url() {
                        resolved_img = u.to_string();
                    }
                }
            }
        }
        let path = format!(
            "/recommendations?seed_artists={}&limit=30",
            url_encode(id)
        );
        let tracks = match self.request_json(HttpMethod::Get, &path, None) {
            Ok(json) => parse_tracks_array(json.get("tracks")),
            Err(Error::HttpStatus { status, .. }) if status == 404 || status == 403 => {
                self.fetch_artist_radio_fallback(id, None)?
            }
            Err(e) => return Err(e),
        };
        let title = if resolved_name.is_empty() {
            "Artist Radio".to_string()
        } else {
            format!("{} Radio", resolved_name)
        };
        Ok(RadioStation {
            seed_uri: format!("spotify:artist:{}", id),
            title,
            subtitle: resolved_name,
            image_url: resolved_img,
            tracks,
        })
    }

    pub fn fetch_track_radio(&self, seed_track: &Track) -> Result<RadioStation> {
        if seed_track.uri.starts_with("spotify:artist:") {
            let artist_id = seed_track
                .uri
                .rsplit(':')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&seed_track.id);
            let artist_name = if !seed_track.name.is_empty() {
                seed_track.name.as_str()
            } else {
                seed_track
                    .artists
                    .first()
                    .map(|a| a.name.as_str())
                    .unwrap_or("")
            };
            let image_url = seed_track.album.best_image_url().unwrap_or("");
            return self.fetch_artist_radio(artist_id, artist_name, image_url);
        }
        if seed_track.id.trim().is_empty() {
            return Err(Error::InvalidInput("Seed track ID is empty".into()));
        }
        let path = format!(
            "/recommendations?seed_tracks={}&limit=30",
            url_encode(&seed_track.id)
        );
        let mut resolved_track: Option<Track> = None;
        let tracks = match self.request_json(HttpMethod::Get, &path, None) {
            Ok(json) => parse_tracks_array(json.get("tracks")),
            Err(Error::HttpStatus { status, .. }) if status == 404 || status == 403 => {
                let effective = if seed_track
                    .artists
                    .first()
                    .map(|a| !a.id.is_empty())
                    .unwrap_or(false)
                {
                    seed_track
                } else {
                    match self.get_track(&seed_track.id) {
                        Ok(full) => {
                            resolved_track = Some(full);
                            resolved_track.as_ref().unwrap()
                        }
                        Err(e @ Error::SignInExpired)
                        | Err(e @ Error::QuotaExhausted)
                        | Err(e @ Error::RateLimited { .. }) => return Err(e),
                        Err(_) => seed_track,
                    }
                };
                self.fetch_track_radio_fallback(effective)?
            }
            Err(e) => return Err(e),
        };

        let meta = resolved_track.as_ref().unwrap_or(seed_track);
        let title_name = if !meta.name.is_empty() {
            meta.name.as_str()
        } else {
            seed_track.name.as_str()
        };
        Ok(RadioStation {
            seed_uri: seed_track.uri.clone(),
            title: format!("{} Radio", title_name),
            subtitle: meta.artists_display(),
            image_url: meta
                .album
                .best_image_url()
                .or_else(|| seed_track.album.best_image_url())
                .unwrap_or("")
                .to_string(),
            tracks,
        })
    }

    fn fetch_track_radio_fallback(&self, seed_track: &Track) -> Result<Vec<Track>> {
        let artist_id = match seed_track.artists.first().map(|a| a.id.as_str()) {
            Some(id) if !id.is_empty() => id,
            _ => {
                return Err(Error::InvalidInput(
                    "Cannot build fallback radio without seed artist ID".into(),
                ));
            }
        };
        self.fetch_artist_radio_fallback(artist_id, Some(seed_track.id.as_str()))
    }

    fn fetch_artist_radio_fallback(
        &self,
        artist_id: &str,
        exclude_track_id: Option<&str>,
    ) -> Result<Vec<Track>> {
        let mut seen: HashSet<String> = HashSet::new();
        if let Some(ex) = exclude_track_id {
            if !ex.is_empty() {
                seen.insert(ex.to_string());
            }
        }
        let mut combined: Vec<Track> = Vec::new();

        // 1. Seed artist's top tracks (uses market=from_token with no-market 400 fallback)
        match self.get_artist_top_tracks(artist_id) {
            Ok(tracks) => {
                for t in tracks {
                    if !t.id.is_empty() && seen.insert(t.id.clone()) {
                        combined.push(t);
                    }
                }
            }
            Err(e @ Error::SignInExpired)
            | Err(e @ Error::QuotaExhausted)
            | Err(e @ Error::RateLimited { .. }) => return Err(e),
            Err(_) => {}
        }

        // 2. Related artists' top tracks (up to 3 related artists, capped at 30 tracks total)
        let rel_path = format!("/artists/{}/related-artists", url_encode(artist_id));
        match self.request_json(HttpMethod::Get, &rel_path, None) {
            Ok(json) => {
                let related = parser::parse_artists(json.get("artists"));
                for rel_artist in related.into_iter().take(3) {
                    if combined.len() >= 30 {
                        break;
                    }
                    if rel_artist.id.is_empty() {
                        continue;
                    }
                    match self.get_artist_top_tracks(&rel_artist.id) {
                        Ok(r_tracks) => {
                            for t in r_tracks {
                                if combined.len() >= 30 {
                                    break;
                                }
                                if !t.id.is_empty() && seen.insert(t.id.clone()) {
                                    combined.push(t);
                                }
                            }
                        }
                        Err(e @ Error::SignInExpired)
                        | Err(e @ Error::QuotaExhausted)
                        | Err(e @ Error::RateLimited { .. }) => return Err(e),
                        Err(_) => {}
                    }
                }
            }
            Err(e @ Error::SignInExpired)
            | Err(e @ Error::QuotaExhausted)
            | Err(e @ Error::RateLimited { .. }) => return Err(e),
            Err(_) => {}
        }

        combined.truncate(30);
        Ok(combined)
    }

    // ========================================================================
    // Playback & Spotify Connect Control
    // ========================================================================

    pub fn get_playback_state(&self) -> Result<Option<PlaybackState>> {
        let json = self.request_json(
            HttpMethod::Get,
            "/me/player?additional_types=track,episode",
            None,
        )?;
        Ok(parser::parse_playback_state(&json))
    }

    pub fn get_devices(&self) -> Result<Vec<ConnectDevice>> {
        let json = self.request_json(HttpMethod::Get, "/me/player/devices", None)?;
        let arr = match json.get("devices").and_then(JsonValue::as_array) {
            Some(a) => a,
            None => return Ok(Vec::new()),
        };
        let mut devices = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(d) = parser::parse_connect_device(item) {
                devices.push(d);
            }
        }
        Ok(devices)
    }

    pub fn transfer_playback(&self, device_id: &str, play: bool) -> Result<()> {
        let body = JsonValue::object(vec![
            (
                "device_ids",
                JsonValue::Array(vec![JsonValue::String(device_id.to_string())]),
            ),
            ("play", JsonValue::Bool(play)),
        ]);
        self.request_json(HttpMethod::Put, "/me/player", Some(&body))?;
        Ok(())
    }

    pub fn play_uris(
        &self,
        device_id: Option<&str>,
        uris: Option<&[String]>,
        context_uri: Option<&str>,
        offset_pos: Option<u32>,
    ) -> Result<()> {
        let path = QueryBuilder::new()
            .param_opt("device_id", device_id)
            .build_url("/me/player/play");

        let mut fields: Vec<(&str, JsonValue)> = Vec::new();
        let is_single_item_ctx = match context_uri {
            Some(u) => u.starts_with("spotify:track:") || u.starts_with("spotify:episode:"),
            None => false,
        };

        if let Some(ctx) = context_uri {
            if is_single_item_ctx {
                fields.push((
                    "uris",
                    JsonValue::Array(vec![JsonValue::String(ctx.to_string())]),
                ));
            } else {
                fields.push(("context_uri", JsonValue::String(ctx.to_string())));
                if let Some(pos) = offset_pos {
                    fields.push((
                        "offset",
                        JsonValue::object(vec![("position", JsonValue::Number(pos as f64))]),
                    ));
                }
            }
        } else if let Some(list) = uris {
            if !list.is_empty() {
                let arr: Vec<JsonValue> = list
                    .iter()
                    .map(|u| JsonValue::String(u.clone()))
                    .collect();
                fields.push(("uris", JsonValue::Array(arr)));
                if let Some(pos) = offset_pos {
                    fields.push((
                        "offset",
                        JsonValue::object(vec![("position", JsonValue::Number(pos as f64))]),
                    ));
                }
            }
        }

        let body_opt = if fields.is_empty() {
            None
        } else {
            Some(JsonValue::object(fields))
        };
        self.request_json(HttpMethod::Put, &path, body_opt.as_ref())?;
        Ok(())
    }

    /// Turns shuffle on, then starts `context_uri`. If the active context forbids shuffle
    /// (HTTP 403 `Restriction violated`, Spotifast #1307/#1346), starts playback first and
    /// enables shuffle afterwards.
    pub fn shuffle_play(
        &self,
        device_id: Option<&str>,
        context_uri: &str,
        offset_pos: Option<u32>,
    ) -> Result<()> {
        match self.set_shuffle(device_id, true) {
            Err(Error::HttpStatus { status: 403, body })
                if body.to_ascii_lowercase().contains("restriction violated") =>
            {
                self.play_uris(device_id, None, Some(context_uri), offset_pos)?;
                let _ = self.set_shuffle(device_id, true);
                Ok(())
            }
            Ok(()) => self.play_uris(device_id, None, Some(context_uri), offset_pos),
            Err(e) => Err(e),
        }
    }

    pub fn pause(&self, device_id: Option<&str>) -> Result<()> {
        let path = QueryBuilder::new()
            .param_opt("device_id", device_id)
            .build_url("/me/player/pause");
        self.request_json(HttpMethod::Put, &path, None)?;
        Ok(())
    }

    pub fn next_track(&self, device_id: Option<&str>) -> Result<()> {
        let path = QueryBuilder::new()
            .param_opt("device_id", device_id)
            .build_url("/me/player/next");
        self.request_json(HttpMethod::Post, &path, None)?;
        Ok(())
    }

    pub fn prev_track(&self, device_id: Option<&str>) -> Result<()> {
        let path = QueryBuilder::new()
            .param_opt("device_id", device_id)
            .build_url("/me/player/previous");
        self.request_json(HttpMethod::Post, &path, None)?;
        Ok(())
    }

    pub fn seek(&self, device_id: Option<&str>, pos_ms: u32) -> Result<()> {
        let path = QueryBuilder::new()
            .param("position_ms", pos_ms.to_string())
            .param_opt("device_id", device_id)
            .build_url("/me/player/seek");
        self.request_json(HttpMethod::Put, &path, None)?;
        Ok(())
    }

    pub fn set_shuffle(&self, device_id: Option<&str>, state: bool) -> Result<()> {
        let path = QueryBuilder::new()
            .param("state", if state { "true" } else { "false" })
            .param_opt("device_id", device_id)
            .build_url("/me/player/shuffle");
        self.request_json(HttpMethod::Put, &path, None)?;
        Ok(())
    }

    pub fn set_repeat(&self, device_id: Option<&str>, mode: RepeatMode) -> Result<()> {
        let path = QueryBuilder::new()
            .param("state", mode.as_spotify_str())
            .param_opt("device_id", device_id)
            .build_url("/me/player/repeat");
        self.request_json(HttpMethod::Put, &path, None)?;
        Ok(())
    }

    pub fn set_volume(&self, device_id: Option<&str>, percent: u8) -> Result<()> {
        let clamped = percent.min(100);
        let path = QueryBuilder::new()
            .param("volume_percent", clamped.to_string())
            .param_opt("device_id", device_id)
            .build_url("/me/player/volume");
        self.request_json(HttpMethod::Put, &path, None)?;
        Ok(())
    }

    fn add_to_queue_locked(&self, device_id: Option<&str>, uri: &str) -> Result<()> {
        let path = QueryBuilder::new()
            .param("uri", uri)
            .param_opt("device_id", device_id)
            .build_url("/me/player/queue");
        self.request_json(HttpMethod::Post, &path, None)?;
        Ok(())
    }

    /// Serializes queue writes through `queue_write_lock` (mirroring Spotifast `queue_writes`)
    /// so concurrent callers cannot interleave queued items out of order.
    pub fn add_to_queue(&self, device_id: Option<&str>, uri: &str) -> Result<()> {
        let _guard = self
            .queue_write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.add_to_queue_locked(device_id, uri)
    }

    /// Sequentially appends multiple URIs to the Spotify queue under `queue_write_lock`,
    /// preserving strict order and intentional duplicates, honoring 429 `Retry-After`
    /// cooldowns without skipping or reordering any URI, and stopping on the first fatal error.
    pub fn add_many_to_queue(
        &self,
        device_id: Option<&str>,
        uris: &[String],
    ) -> (usize, Result<()>) {
        let _guard = self
            .queue_write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (added, uri) in uris.iter().enumerate() {
            let mut extra_rate_limit_retries: u32 = 0;
            loop {
                match self.add_to_queue_locked(device_id, uri) {
                    Ok(()) => break,
                    Err(Error::RateLimited { retry_after_secs })
                        if extra_rate_limit_retries < MAX_RATE_LIMIT_RETRIES =>
                    {
                        extra_rate_limit_retries += 1;
                        let wait = retry_after_secs.min(MAX_RETRY_AFTER_SECS);
                        self.extend_cooldown(Duration::from_secs(wait));
                        self.wait_for_cooldown();
                    }
                    Err(err) => return (added, Err(err)),
                }
            }
        }
        (uris.len(), Ok(()))
    }

    pub fn get_queue(&self) -> Result<QueueState> {
        let json = self.request_json(HttpMethod::Get, "/me/player/queue", None)?;
        let currently_playing = json.get("currently_playing").and_then(parser::parse_track);
        let queue = parse_tracks_array(json.get("queue"));
        Ok(QueueState {
            currently_playing,
            queue,
        })
    }
}

// ============================================================================
// Playlist Classification & Internal Helpers
// ============================================================================

/// Identifies Spotify "Made for you" editorial playlists in English and Russian.
pub fn is_made_for_you_playlist(pl: &PlaylistSummary) -> bool {
    let lower = pl.name.to_lowercase();
    lower.contains("discover weekly")
        || lower.contains("открытия недели")
        || lower.contains("release radar")
        || lower.contains("радар новинок")
        || lower.starts_with("daily mix")
        || lower.starts_with("микс дня")
        || lower.contains("daylist")
        || lower.contains("time capsule")
        || lower.contains("on repeat")
        || lower.contains("repeat rewind")
}

/// Identifies Spotify "Your top mixes" editorial playlists.
///
/// Requires `owner == "Spotify"` OR an exact editorial mix title pattern so arbitrary
/// user playlists like `"Gym Mix"` by `"Alice"` are NEVER misclassified.
pub fn is_top_mix_playlist(pl: &PlaylistSummary) -> bool {
    let owner_is_spotify = pl.owner_name.eq_ignore_ascii_case("spotify");
    let lower = pl.name.to_lowercase();
    if owner_is_spotify {
        return lower.ends_with(" mix")
            || lower.contains("top mixes")
            || lower.contains("микс");
    }
    lower.starts_with("daily mix")
        || lower.starts_with("микс дня")
        || lower == "your top mixes"
        || lower == "made for you"
}

fn parse_paged<T, F>(val: &JsonValue, mut f: F) -> PagedItems<T>
where
    F: FnMut(&JsonValue) -> Option<T>,
{
    let total = val
        .get("total")
        .and_then(JsonValue::as_u64)
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0);
    let limit = val
        .get("limit")
        .and_then(JsonValue::as_u64)
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0);
    let offset = val
        .get("offset")
        .and_then(JsonValue::as_u64)
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0);
    let next = val
        .get("next")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let items = match val.get("items").and_then(JsonValue::as_array) {
        Some(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for entry in arr {
                if let Some(parsed) = f(entry) {
                    out.push(parsed);
                }
            }
            out
        }
        None => Vec::new(),
    };

    PagedItems {
        items,
        total,
        limit,
        offset,
        next,
    }
}

fn parse_cursor_paged<T, F>(val: &JsonValue, mut f: F) -> CursorPagedItems<T>
where
    F: FnMut(&JsonValue) -> Option<T>,
{
    let total = val
        .get("total")
        .and_then(JsonValue::as_u64)
        .map(|n| n.min(u32::MAX as u64) as u32);
    let next = val
        .get("next")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let cursors = val.get("cursors");
    let after = cursors
        .and_then(|c| c.get("after"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let before = cursors
        .and_then(|c| c.get("before"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let items = match val.get("items").and_then(JsonValue::as_array) {
        Some(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for entry in arr {
                if let Some(parsed) = f(entry) {
                    out.push(parsed);
                }
            }
            out
        }
        None => Vec::new(),
    };

    CursorPagedItems {
        items,
        total,
        next,
        after,
        before,
    }
}

fn parse_items_array<T, F>(val: &JsonValue, mut f: F) -> Vec<T>
where
    F: FnMut(&JsonValue) -> Option<T>,
{
    let arr = match val.get("items").and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        if let Some(parsed) = f(entry) {
            out.push(parsed);
        }
    }
    out
}

fn parse_tracks_array(val: Option<&JsonValue>) -> Vec<Track> {
    let arr = match val.and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        if let Some(t) = parser::parse_track(entry) {
            out.push(t);
        }
    }
    out
}

fn parse_recently_played(val: &JsonValue) -> Vec<Track> {
    let arr = match val.get("items").and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        if let Some(track) = entry.get("track").and_then(parser::parse_track) {
            if !track.id.is_empty() && seen.insert(track.id.clone()) {
                out.push(track);
            }
        }
    }
    out
}

fn playlist_to_card(pl: &PlaylistSummary) -> ShortcutCard {
    ShortcutCard {
        id: pl.id.clone(),
        uri: pl.uri.clone(),
        title: pl.name.clone(),
        subtitle: pl.owner_name.clone(),
        kind: ContentKind::Playlist,
        image_url: spotirust_core::models::pick_image_url(&pl.images, 300).unwrap_or("").to_string(),
        accent_rgb: [29, 185, 84],
    }
}

fn track_to_card(t: &Track) -> ShortcutCard {
    ShortcutCard {
        id: t.id.clone(),
        uri: t.uri.clone(),
        title: t.name.clone(),
        subtitle: t.artists_display(),
        kind: ContentKind::Track,
        image_url: t.album.best_image_url().unwrap_or("").to_string(),
        accent_rgb: [40, 40, 40],
    }
}

fn artist_to_card(a: &ArtistSummary) -> ShortcutCard {
    ShortcutCard {
        id: a.id.clone(),
        uri: a.uri.clone(),
        title: a.name.clone(),
        subtitle: "Artist".into(),
        kind: ContentKind::Artist,
        image_url: String::new(),
        accent_rgb: [64, 64, 64],
    }
}

fn album_to_card(a: &AlbumSummary) -> ShortcutCard {
    let cap: usize = a
        .artists
        .iter()
        .map(|ar| ar.name.len() + 2)
        .sum();
    let mut subtitle = String::with_capacity(cap);
    for (i, ar) in a.artists.iter().enumerate() {
        if i > 0 {
            subtitle.push_str(", ");
        }
        subtitle.push_str(&ar.name);
    }
    ShortcutCard {
        id: a.id.clone(),
        uri: a.uri.clone(),
        title: a.name.clone(),
        subtitle,
        kind: ContentKind::Album,
        image_url: a.best_image_url().unwrap_or("").to_string(),
        accent_rgb: [50, 70, 90],
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_auth::TokenSet;
    use spotirust_core::http::{HttpResponse, MockHttpClient};
    use std::collections::VecDeque;

    fn valid_token_manager(access: &str) -> Arc<TokenManager> {
        Arc::new(TokenManager::new(Some(TokenSet {
            client_id: "cid_test".into(),
            access_token: access.into(),
            refresh_token: "ref_test".into(),
            expires_at_epoch: now_epoch_secs() + 3600,
            scope: "streaming".into(),
        })))
    }

    struct SequenceTransport {
        responses: Mutex<VecDeque<HttpResponse>>,
        requests: Mutex<Vec<HttpRequest>>,
    }

    impl SequenceTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: Mutex::new(VecDeque::from(responses)),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn recorded(&self) -> Vec<HttpRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn urls(&self) -> Vec<String> {
            self.recorded().into_iter().map(|r| r.url).collect()
        }
    }

    impl HttpTransport for SequenceTransport {
        fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
            self.requests.lock().unwrap().push(req.clone());
            match self.responses.lock().unwrap().pop_front() {
                Some(r) => Ok(r),
                None => Err(Error::Network(format!("No scripted response for {}", req.url))),
            }
        }
    }

    fn resp(status: u16, headers: Vec<(&str, &str)>, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn test_401_auto_refresh_once_and_5xx_get_retry() {
        let transport = SequenceTransport::new(vec![
            // 1. Initial GET /me -> 401 Unauthorized
            resp(401, vec![], r#"{"error":{"status":401,"message":"expired"}}"#),
            // 2. Refresh POST /api/token -> 200 new token
            resp(
                200,
                vec![],
                r#"{"access_token":"FRESH_TOKEN","expires_in":3600}"#,
            ),
            // 3. Retried GET /me -> 502 Bad Gateway (triggers 1 automatic 5xx GET retry)
            resp(502, vec![], "Bad Gateway"),
            // 4. Retried GET /me -> 200 OK
            resp(
                200,
                vec![],
                r#"{"id":"u42","display_name":"Alex","country":"MD","product":"premium"}"#,
            ),
        ]);
        let tokens = valid_token_manager("STALE_TOKEN");
        let api = SpotifyApi::new(transport, Arc::clone(&tokens)).with_retry_sleep(false);

        let me = api.get_me().unwrap();
        assert_eq!(me.id, "u42");
        assert_eq!(me.display_name, "Alex");

        let reqs = api.transport().recorded();
        assert_eq!(reqs.len(), 4);
        assert!(reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Bearer STALE_TOKEN"));
        assert!(reqs[3]
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Bearer FRESH_TOKEN"));
    }

    #[test]
    fn test_429_shared_cooldown_capped_and_quota_exceeded() {
        // Retry-After 120s must be capped at 30s, set shared cooldown_until, and succeed on retry
        let transport = SequenceTransport::new(vec![
            resp(
                429,
                vec![("Retry-After", "120")],
                r#"{"error":{"status":429,"message":"slow down"}}"#,
            ),
            resp(200, vec![], r#"{"id":"u1","display_name":"OK"}"#),
        ]);
        let api = SpotifyApi::new(transport, valid_token_manager("TOK")).with_retry_sleep(false);
        assert!(!api.is_cooling_down());
        let me = api.get_me().unwrap();
        assert_eq!(me.id, "u1");
        assert_eq!(api.last_retry_after_secs(), 30);
        assert!(api.is_cooling_down());

        // QUOTA_EXCEEDED returns Error::QuotaExhausted immediately without retrying
        let quota_transport = SequenceTransport::new(vec![resp(
            429,
            vec![("Retry-After", "5")],
            r#"{"error":{"status":429,"message":"Too many requests","reason":"QUOTA_EXCEEDED"}}"#,
        )]);
        let api_q =
            SpotifyApi::new(quota_transport, valid_token_manager("TOK")).with_retry_sleep(false);
        assert_eq!(api_q.get_me().unwrap_err(), Error::QuotaExhausted);
        assert_eq!(api_q.transport().recorded().len(), 1);
    }

    #[test]
    fn test_search_null_playlist_filtering_dev_limit_and_generation_wire() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/v1/search",
            200,
            vec![],
            br#"{
                "tracks": {
                    "total": 1,
                    "items": [{
                        "id": "t1",
                        "uri": "spotify:track:t1",
                        "name": "Instant Crush",
                        "duration_ms": 337000,
                        "artists": [{"id": "a1", "uri": "spotify:artist:a1", "name": "Daft Punk"}],
                        "album": {"id": "al1", "uri": "spotify:album:al1", "name": "RAM", "images": [{"url": "https://img/1.jpg", "width": 300, "height": 300}]}
                    }]
                },
                "playlists": {
                    "items": [
                        null,
                        {"id": "pl1", "uri": "spotify:playlist:pl1", "name": "Synthwave", "owner": {"display_name": "Spotify"}, "tracks": {"total": 42}},
                        null,
                        {"id": "", "name": ""}
                    ]
                }
            }"#.to_vec(),
        );
        let api = SpotifyApi::new(mock, valid_token_manager("TOK"));
        // limit=0 uses Dev Mode default (10); offset=5000 clamps to 1000
        let gen = SearchGeneration::new();
        let ticket1 = gen.next();
        let res = api
            .search_with_generation(&gen, ticket1, "daft punk", &["track", "playlist"], 0, 5000)
            .unwrap()
            .unwrap();
        assert_eq!(res.tracks.len(), 1);
        assert_eq!(res.playlists.len(), 1);
        assert_eq!(res.playlists[0].total_tracks, 42);

        let reqs = api.transport().recorded_requests();
        assert!(reqs[0].url.contains("limit=10"));
        assert!(reqs[0].url.contains("offset=1000"));

        // Superseded ticket returns Ok(None) without issuing HTTP request
        let _ticket2 = gen.next();
        let superseded = api
            .search_with_generation(&gen, ticket1, "old query", &["track"], 10, 0)
            .unwrap();
        assert!(superseded.is_none());
        assert_eq!(api.transport().recorded_requests().len(), 1);
    }

    #[test]
    fn test_search_full_all_six_types_cyrillic_utf8_pagination_and_debouncer() {
        let transport = SequenceTransport::new(vec![
            resp(
                200,
                vec![],
                r#"{
                    "tracks": {"total": 2, "limit": 10, "offset": 0, "next": "https://api.spotify.com/v1/search?offset=10", "items": [{"id":"t1","uri":"spotify:track:t1","name":"Группа крови","duration_ms":284000}]},
                    "artists": {"total": 1, "limit": 10, "offset": 0, "items": [{"id":"ar1","uri":"spotify:artist:ar1","name":"Кино","genres":["russian rock"],"followers":{"total":2500000},"popularity":78,"images":[{"url":"https://img/kino.jpg","width":640,"height":640}]}]},
                    "albums": {"total": 1, "limit": 10, "offset": 0, "items": [{"id":"al1","uri":"spotify:album:al1","name":"Группа крови","release_date":"1988"}]},
                    "playlists": {"total": 2, "limit": 10, "offset": 0, "items": [null, {"id":"pl1","uri":"spotify:playlist:pl1","name":"Русский рок","owner":{"id":"spotify"},"items":{"total":55}}]},
                    "shows": {"total": 1, "limit": 10, "offset": 0, "items": [{"id":"sh1","uri":"spotify:show:sh1","name":"История рока","publisher":"Подкаст","total_episodes":12}]},
                    "episodes": {"total": 2, "limit": 10, "offset": 0, "items": [null, {"id":"ep1","uri":"spotify:episode:ep1","name":"Виктор Цой","duration_ms":1800000,"release_date":"2023-06-21","resume_point":{"resume_position_ms":120000,"fully_played":false},"show":{"name":"История рока","images":[{"url":"https://img/show.jpg","width":300,"height":300}]}}]}
                }"#,
            ),
            resp(
                200,
                vec![],
                r#"{
                    "tracks": {"total": 2, "limit": 10, "offset": 10, "next": null, "items": [{"id":"t2","uri":"spotify:track:t2","name":"Звезда по имени Солнце","duration_ms":225000}]}
                }"#,
            ),
        ]);

        let api = SpotifyApi::new(transport, valid_token_manager("TOK"));
        let mut debouncer = SearchDebouncer::new(300);
        debouncer.on_input("Кин", 100);
        assert!(debouncer.poll_ready(350).is_none());
        debouncer.on_input("Кино группа крови", 350);
        assert!(debouncer.poll_ready(600).is_none());
        let (ready_q, ticket) = debouncer.poll_ready(650).unwrap();
        assert_eq!(ready_q, "Кино группа крови");

        let mut full = api
            .search_full_with_generation(
                debouncer.generation(),
                ticket,
                &ready_q,
                SearchFilter::All,
                10,
                0,
            )
            .unwrap()
            .unwrap();

        assert_eq!(full.tracks.items.len(), 1);
        assert_eq!(full.artists.items.len(), 1);
        assert_eq!(full.artists.items[0].followers, 2_500_000);
        assert_eq!(full.artists.items[0].genres, vec!["russian rock".to_string()]);
        assert_eq!(full.albums.items.len(), 1);
        assert_eq!(full.playlists.items.len(), 1);
        assert_eq!(full.playlists.items[0].owner_name, "Spotify");
        assert_eq!(full.playlists.items[0].total_tracks, 55);
        assert_eq!(full.shows.items.len(), 1);
        assert_eq!(full.episodes.items.len(), 1);
        assert_eq!(full.episodes.items[0].show_name, "История рока");
        assert_eq!(full.episodes.items[0].resume_ms(), Some(120_000));
        assert_eq!(
            full.episodes.items[0].best_image_url(),
            Some("https://img/show.jpg")
        );

        // Verify UTF-8 Cyrillic percent-encoding and all 6 types in URL
        let req0 = &api.transport().recorded()[0];
        assert!(req0.url.contains("q=%D0%9A%D0%B8%D0%BD%D0%BE%20"));
        assert!(req0
            .url
            .contains("type=track%2Cartist%2Calbum%2Cplaylist%2Cshow%2Cepisode"));

        // Paginate tracks next page
        let page2 = api
            .search_next_page(&full, SearchFilter::Tracks, 10)
            .unwrap()
            .unwrap();
        full.append(SearchFilter::Tracks, page2);
        assert_eq!(full.tracks.items.len(), 2);
        assert_eq!(full.tracks.items[1].id, "t2");
        assert_eq!(full.next_offset(SearchFilter::Tracks), None);
    }

    #[test]
    fn test_top_mix_user_vs_spotify_and_russian_editorial_names() {
        let user_mix = PlaylistSummary {
            id: "u1".into(),
            uri: "spotify:playlist:u1".into(),
            name: "Gym Mix".into(),
            owner_name: "Alice".into(),
            ..PlaylistSummary::default()
        };
        assert!(!is_top_mix_playlist(&user_mix));

        let spotify_mix = PlaylistSummary {
            id: "s1".into(),
            uri: "spotify:playlist:s1".into(),
            name: "Chill Mix".into(),
            owner_name: "Spotify".into(),
            ..PlaylistSummary::default()
        };
        assert!(is_top_mix_playlist(&spotify_mix));

        let ru_dw = PlaylistSummary {
            id: "ru1".into(),
            uri: "spotify:playlist:ru1".into(),
            name: "Открытия недели".into(),
            owner_name: "Spotify".into(),
            ..PlaylistSummary::default()
        };
        assert!(is_made_for_you_playlist(&ru_dw));
    }

    #[test]
    fn test_home_feed_cross_account_cache_generation_guard() {
        struct SignOutMidFetchTransport {
            tokens: Arc<TokenManager>,
            triggered: Mutex<bool>,
        }
        impl HttpTransport for SignOutMidFetchTransport {
            fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
                if req.url.contains("/me/playlists") {
                    let mut flag = self.triggered.lock().unwrap();
                    if !*flag {
                        *flag = true;
                        // Simulate user signing out / switching account mid-fetch!
                        self.tokens.sign_out();
                    }
                }
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: br#"{"items":[]}"#.to_vec(),
                })
            }
        }

        let tokens = valid_token_manager("TOK_A");
        let transport = SignOutMidFetchTransport {
            tokens: Arc::clone(&tokens),
            triggered: Mutex::new(false),
        };
        let api = SpotifyApi::new(transport, Arc::clone(&tokens));
        let err = api.fetch_home_feed().unwrap_err();
        assert_eq!(err, Error::SignInExpired);

        // Cache MUST remain empty after cross-account generation mismatch
        assert!(api.home_cache.lock().unwrap().cached.is_none());
    }

    #[test]
    fn test_home_feed_made_for_you_and_stale_cache_on_error() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/me/player/recently-played",
            200,
            vec![],
            br#"{"items":[{"track":{"id":"t_rec","uri":"spotify:track:t_rec","name":"Around the World","artists":[{"id":"a1","name":"Daft Punk"}]}}]}"#.to_vec(),
        );
        mock.stub(
            "/me/top/tracks",
            200,
            vec![],
            br#"{"items":[{"id":"t_top","uri":"spotify:track:t_top","name":"Veridis Quo","artists":[{"id":"a1","name":"Daft Punk"}]}]}"#.to_vec(),
        );
        mock.stub(
            "/me/top/artists",
            200,
            vec![],
            br#"{"items":[{"id":"a1","uri":"spotify:artist:a1","name":"Daft Punk"}]}"#.to_vec(),
        );
        mock.stub(
            "/browse/new-releases",
            200,
            vec![],
            br#"{"albums":{"items":[{"id":"al_new","uri":"spotify:album:al_new","name":"New Album","artists":[{"id":"a1","name":"Daft Punk"}]}]}}"#.to_vec(),
        );
        mock.stub(
            "/me/playlists",
            200,
            vec![],
            r#"{"items":[
                {"id":"dw","uri":"spotify:playlist:dw","name":"Открытия недели","owner":{"display_name":"Spotify"},"tracks":{"total":30}},
                {"id":"dm1","uri":"spotify:playlist:dm1","name":"Daily Mix 1","owner":{"display_name":"Spotify"},"tracks":{"total":50}},
                {"id":"mix1","uri":"spotify:playlist:mix1","name":"Chill Mix","owner":{"display_name":"Spotify"},"tracks":{"total":50}},
                {"id":"user_mix","uri":"spotify:playlist:user_mix","name":"Workout Mix","owner":{"display_name":"Bob"},"tracks":{"total":20}},
                {"id":"dj","uri":"spotify:playlist:37i9dQZF1EYkqdzj48dyYq","name":"DJ","owner":{"display_name":"Spotify"}}
            ],"total":5,"limit":50,"offset":0}"#.as_bytes().to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK")).with_retry_sleep(false);
        let feed = api.fetch_home_feed().unwrap();
        assert!(feed.hero.is_some());

        let mfy = feed.shelves.iter().find(|s| s.id == "made_for_you").unwrap();
        assert_eq!(mfy.items.len(), 2); // Открытия недели + Daily Mix 1 (DJ filtered)
        let mixes = feed.shelves.iter().find(|s| s.id == "your_top_mixes").unwrap();
        assert_eq!(mixes.items.len(), 1); // Only Chill Mix by Spotify, NOT Bob's Workout Mix!
        assert_eq!(mixes.items[0].title, "Chill Mix");

        let count_after_first = api.transport().recorded_requests().len();
        let cached = api.fetch_home_feed().unwrap();
        assert_eq!(cached.shelves.len(), feed.shelves.len());
        assert_eq!(api.transport().recorded_requests().len(), count_after_first);

        api.transport()
            .stub("/me/player/recently-played", 500, vec![], b"err".to_vec());
        api.transport()
            .stub("/me/top/tracks", 500, vec![], b"err".to_vec());
        api.transport()
            .stub("/me/top/artists", 500, vec![], b"err".to_vec());
        api.transport()
            .stub("/browse/new-releases", 500, vec![], b"err".to_vec());
        api.transport()
            .stub("/me/playlists", 500, vec![], b"err".to_vec());
        let stale = api.fetch_home_feed_force(true).unwrap();
        assert_eq!(stale.shelves.len(), feed.shelves.len());
    }

    #[test]
    fn test_track_radio_fallback_and_quota_propagation() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/v1/recommendations",
            404,
            vec![],
            br#"{"error":{"status":404,"message":"Not found"}}"#.to_vec(),
        );
        mock.stub(
            "/v1/artists/a1/top-tracks",
            200,
            vec![],
            br#"{"tracks":[
                {"id":"seed_1","uri":"spotify:track:seed_1","name":"Seed Song","artists":[{"id":"a1","name":"Artist One"}]},
                {"id":"t_a1","uri":"spotify:track:t_a1","name":"Top Track 1","artists":[{"id":"a1","name":"Artist One"}]}
            ]}"#.to_vec(),
        );
        mock.stub(
            "/v1/artists/a1/related-artists",
            200,
            vec![],
            br#"{"artists":[{"id":"a2","uri":"spotify:artist:a2","name":"Artist Two"}]}"#.to_vec(),
        );
        mock.stub(
            "/v1/artists/a2/top-tracks",
            200,
            vec![],
            br#"{"tracks":[
                {"id":"t_a2","uri":"spotify:track:t_a2","name":"Related Track","artists":[{"id":"a2","name":"Artist Two"}]}
            ]}"#.to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK"));
        let seed = Track {
            id: "seed_1".into(),
            uri: "spotify:track:seed_1".into(),
            name: "Seed Song".into(),
            artists: vec![ArtistSummary {
                id: "a1".into(),
                uri: "spotify:artist:a1".into(),
                name: "Artist One".into(),
            }],
            ..Track::default()
        };
        let radio = api.fetch_track_radio(&seed).unwrap();
        assert_eq!(radio.title, "Seed Song Radio");
        assert_eq!(radio.tracks.len(), 2);

        // QuotaExhausted during fallback MUST propagate immediately instead of being swallowed
        let mock_quota = MockHttpClient::new();
        mock_quota.stub(
            "/v1/recommendations",
            404,
            vec![],
            br#"{"error":{"status":404,"message":"Not found"}}"#.to_vec(),
        );
        mock_quota.stub(
            "/v1/artists/a1/top-tracks",
            429,
            vec![],
            br#"{"error":{"status":429,"message":"Too many requests","reason":"QUOTA_EXCEEDED"}}"#.to_vec(),
        );
        let api_q = SpotifyApi::new(mock_quota, valid_token_manager("TOK"));
        assert_eq!(
            api_q.fetch_track_radio(&seed).unwrap_err(),
            Error::QuotaExhausted
        );
    }

    #[test]
    fn test_playback_connect_and_library_endpoints() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/me/player/devices",
            200,
            vec![],
            br#"{"devices":[{"id":"dev1","name":"LG OLED TV","type":"TV","is_active":true,"is_restricted":false,"volume_percent":70}]}"#.to_vec(),
        );
        mock.stub(
            "/me/player/queue",
            200,
            vec![],
            br#"{"currently_playing":{"id":"t0","uri":"spotify:track:t0","name":"Now"},"queue":[{"id":"t1","uri":"spotify:track:t1","name":"Next"}]}"#.to_vec(),
        );
        mock.stub(
            "/me/player?additional_types",
            200,
            vec![],
            br#"{"is_playing":true,"progress_ms":42000,"shuffle_state":true,"repeat_state":"context","timestamp":1700000000000,"device":{"id":"dev1","name":"LG OLED TV","type":"TV","is_active":true,"volume_percent":70},"item":{"id":"t0","uri":"spotify:track:t0","name":"Now","duration_ms":200000}}"#.to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK"));
        let devs = api.get_devices().unwrap();
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].name, "LG OLED TV");

        let state = api.get_playback_state().unwrap().unwrap();
        assert!(state.is_playing);
        assert_eq!(state.repeat, RepeatMode::Context);

        let q = api.get_queue().unwrap();
        assert_eq!(q.currently_playing.unwrap().id, "t0");
        assert_eq!(q.queue.len(), 1);

        let write_mock = MockHttpClient::new();
        write_mock.stub("/me/player", 204, vec![], Vec::new());
        write_mock.stub("/me/library?uris=", 200, vec![], Vec::new());
        let wapi = SpotifyApi::new(write_mock, valid_token_manager("TOK"));
        wapi.transfer_playback("dev1", true).unwrap();
        wapi.play_uris(Some("dev1"), None, Some("spotify:playlist:pl1"), Some(2))
            .unwrap();
        wapi.pause(Some("dev1")).unwrap();
        wapi.next_track(Some("dev1")).unwrap();
        wapi.prev_track(Some("dev1")).unwrap();
        wapi.seek(Some("dev1"), 60_000).unwrap();
        wapi.set_shuffle(Some("dev1"), true).unwrap();
        wapi.set_repeat(Some("dev1"), RepeatMode::Track).unwrap();
        wapi.set_volume(Some("dev1"), 85).unwrap();
        wapi.add_to_queue(Some("dev1"), "spotify:track:t9").unwrap();
        wapi.set_track_liked("t9", true).unwrap();
        wapi.set_track_liked("t9", false).unwrap();
        assert_eq!(wapi.transport().recorded_requests().len(), 12);
    }

    #[test]
    fn test_library_parsers_and_2026_playlist_item_shape() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/me/tracks?limit=",
            200,
            vec![],
            br#"{"items":[{"track":{"id":"l1","uri":"spotify:track:l1","name":"Liked Song","duration_ms":210000}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/me/albums?limit=",
            200,
            vec![],
            br#"{"items":[{"album":{"id":"al1","uri":"spotify:album:al1","name":"Discovery","release_date":"2001-03-12","total_tracks":14}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/me/following?type=artist",
            200,
            vec![],
            br#"{"artists":{"items":[{"id":"ar1","uri":"spotify:artist:ar1","name":"Daft Punk","followers":{"total":9000000},"genres":["french house"]}],"cursors":{"after":"ar1"},"total":2,"next":"https://api.spotify.com/v1/me/following?after=ar1"}}"#.to_vec(),
        );
        mock.stub(
            "/me/shows?limit=",
            200,
            vec![],
            br#"{"items":[{"show":{"id":"sh1","uri":"spotify:show:sh1","name":"Tech Pod","publisher":"Studio","total_episodes":50}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/playlists/pl9/items",
            200,
            vec![],
            br#"{"items":[
                {"track":{"id":"p1","uri":"spotify:track:p1","name":"Classic Track"}},
                {"item":{"id":"p2","uri":"spotify:track:p2","name":"2026 Item Track"}},
                {"track":null}
            ],"total":3,"limit":50,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/albums/al1/tracks",
            200,
            vec![],
            br#"{"items":[{"id":"at1","uri":"spotify:track:at1","name":"One More Time","track_number":1}],"total":1,"limit":50,"offset":0}"#.to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK"));
        let liked = api.fetch_liked_songs(20, 0).unwrap();
        assert_eq!(liked.items.len(), 1);
        assert!(liked.items[0].liked);

        let albums = api.fetch_saved_albums(20, 0).unwrap();
        assert_eq!(albums.items[0].name, "Discovery");

        let artists = api.fetch_followed_artists(20).unwrap();
        assert_eq!(artists[0].name, "Daft Punk");

        let artists_page = api.fetch_followed_artists_page(None, 20).unwrap();
        assert_eq!(artists_page.items.len(), 1);
        assert_eq!(artists_page.after.as_deref(), Some("ar1"));
        assert_eq!(artists_page.items[0].followers, 9_000_000);
        assert!(artists_page.has_more());

        let shows = api.fetch_saved_shows(20, 0).unwrap();
        assert_eq!(shows.items[0].total_episodes, 50);

        let pl_tracks = api.fetch_playlist_tracks("pl9", 50, 0).unwrap();
        assert_eq!(pl_tracks.items.len(), 2);
        assert_eq!(pl_tracks.items[0].id, "p1");
        assert_eq!(pl_tracks.items[1].id, "p2");

        let al_tracks = api.fetch_album_tracks("al1", 50, 0).unwrap();
        assert_eq!(al_tracks.items[0].track_number, 1);
    }

    #[test]
    fn test_full_library_mutations_checks_catalog_and_recents() {
        let mock = MockHttpClient::new();
        mock.stub("/me/library/contains?uris=spotify%3Atrack", 200, vec![], b"[true,false]".to_vec());
        mock.stub("/me/library/contains?uris=spotify%3Aalbum", 200, vec![], b"[false,true]".to_vec());
        mock.stub("/me/library/contains?uris=spotify%3Aartist", 200, vec![], b"[true]".to_vec());
        mock.stub("/me/library/contains?uris=spotify%3Ashow", 200, vec![], b"[true]".to_vec());
        mock.stub("/me/library/contains?uris=spotify%3Aepisode", 200, vec![], b"[false]".to_vec());
        mock.stub("/me/library?uris=", 200, vec![], Vec::new());
        mock.stub(
            "/me/episodes?limit=",
            200,
            vec![],
            br#"{"items":[{"episode":{"id":"ep9","uri":"spotify:episode:ep9","name":"Saved Ep","duration_ms":600000,"resume_point":{"resume_position_ms":45000,"fully_played":false}}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/shows/sh1/episodes",
            200,
            vec![],
            br#"{"items":[{"id":"ep1","uri":"spotify:episode:ep1","name":"Ep 1","duration_ms":300000}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/artists/ar1/top-tracks",
            200,
            vec![],
            br#"{"tracks":[{"id":"tt1","uri":"spotify:track:tt1","name":"Top 1"}]}"#.to_vec(),
        );
        mock.stub(
            "/artists/ar1/albums",
            200,
            vec![],
            br#"{"items":[{"id":"aa1","uri":"spotify:album:aa1","name":"Album A","release_date":"2020"}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/artists/ar_profile",
            200,
            vec![],
            br#"{"id":"ar_profile","uri":"spotify:artist:ar_profile","name":"Daft Punk","followers":{"total":100}}"#.to_vec(),
        );
        mock.stub(
            "/me/player/recently-played",
            200,
            vec![],
            br#"{"items":[{"track":{"id":"r1","uri":"spotify:track:r1","name":"Recent 1"},"played_at":"2026-12-14T10:00:00Z","context":{"uri":"spotify:playlist:p1","type":"playlist"}}],"cursors":{"after":"1700000001","before":"1700000000"}}"#.to_vec(),
        );
        mock.stub(
            "/me/top/tracks",
            200,
            vec![],
            br#"{"items":[{"id":"top1","uri":"spotify:track:top1","name":"Top Track"}],"total":1,"limit":10,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/me/top/artists",
            200,
            vec![],
            br#"{"items":[{"id":"top_ar1","uri":"spotify:artist:top_ar1","name":"Top Artist","popularity":88}],"total":1,"limit":10,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/recommendations",
            200,
            vec![],
            br#"{"tracks":[{"id":"rec1","uri":"spotify:track:rec1","name":"Recommended"}]}"#.to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK"));

        assert_eq!(api.check_saved_tracks(&["t1", "t2"]).unwrap(), vec![true, false]);
        api.save_tracks(&["t1", "t2"]).unwrap();
        api.remove_saved_tracks(&["t1"]).unwrap();

        assert_eq!(api.check_saved_albums(&["al1", "al2"]).unwrap(), vec![false, true]);
        api.save_albums(&["al1"]).unwrap();
        api.remove_saved_albums(&["al1"]).unwrap();

        assert_eq!(api.check_following_artists(&["ar1"]).unwrap(), vec![true]);
        api.follow_artists(&["ar1"]).unwrap();
        api.unfollow_artists(&["ar1"]).unwrap();

        assert_eq!(api.check_saved_shows(&["sh1"]).unwrap(), vec![true]);
        api.save_shows(&["sh1"]).unwrap();
        api.remove_saved_shows(&["sh1"]).unwrap();

        assert_eq!(api.check_saved_episodes(&["ep9"]).unwrap(), vec![false]);
        api.save_episodes(&["ep9"]).unwrap();
        api.remove_saved_episodes(&["ep9"]).unwrap();

        let saved_eps = api.fetch_saved_episodes(20, 0).unwrap();
        assert_eq!(saved_eps.items[0].id, "ep9");
        assert_eq!(saved_eps.items[0].resume_ms(), Some(45_000));

        let show_eps = api.fetch_show_episodes("sh1", 20, 0).unwrap();
        assert_eq!(show_eps.items[0].id, "ep1");

        let artist = api.fetch_artist("ar_profile").unwrap();
        assert_eq!(artist.name, "Daft Punk");
        let top_tracks = api.fetch_artist_top_tracks("ar1").unwrap();
        assert_eq!(top_tracks[0].id, "tt1");
        let artist_albums = api
            .fetch_artist_albums("ar1", Some("album,single"), 20, 0)
            .unwrap();
        assert_eq!(artist_albums.items[0].id, "aa1");

        let recents = api.fetch_recently_played(20, None, None).unwrap();
        assert_eq!(recents.items.len(), 1);
        assert_eq!(recents.items[0].track.id, "r1");
        assert_eq!(
            recents.items[0].played_at.as_deref(),
            Some("2026-12-14T10:00:00Z")
        );
        assert_eq!(recents.after.as_deref(), Some("1700000001"));

        let my_top_t = api.fetch_top_tracks("short_term", 10, 0).unwrap();
        assert_eq!(my_top_t.items[0].id, "top1");
        let my_top_a = api.fetch_top_artists("medium_term", 10, 0).unwrap();
        assert_eq!(my_top_a.items[0].popularity, 88);
        let recs = api.fetch_recommendations(&["t1"], &["ar1"], 10).unwrap();
        assert_eq!(recs[0].id, "rec1");
    }

    #[test]
    fn test_shuffle_play_restriction_fallback_and_add_many_to_queue() {
        let transport = SequenceTransport::new(vec![
            // shuffle -> 403 Restriction violated
            resp(
                403,
                vec![],
                r#"{"error":{"status":403,"message":"Player command failed: Restriction violated"}}"#,
            ),
            // play -> 204
            resp(204, vec![], ""),
            // shuffle -> 204
            resp(204, vec![], ""),
            // add_many_to_queue: first succeeds, second fails 403
            resp(204, vec![], ""),
            resp(403, vec![], r#"{"error":{"status":403,"message":"Forbidden"}}"#),
        ]);

        let api = SpotifyApi::new(transport, valid_token_manager("TOK")).with_retry_sleep(false);
        api.shuffle_play(Some("dev1"), "spotify:playlist:p1", None)
            .unwrap();

        let uris = vec![
            "spotify:track:a".to_string(),
            "spotify:track:b".to_string(),
            "spotify:track:a".to_string(),
        ];
        let (added, res) = api.add_many_to_queue(Some("dev1"), &uris);
        assert_eq!(added, 1);
        assert!(res.is_err());
    }

    #[test]
    fn test_playlist_2026_items_404_fallback_positions_and_is_local() {
        let transport = SequenceTransport::new(vec![
            // First call: /playlists/pl_legacy/items -> 404
            resp(404, vec![], r#"{"error":{"status":404,"message":"Not found"}}"#),
            // Fallback call: /playlists/pl_legacy/tracks -> 200 with null, local, and playable rows
            resp(
                200,
                vec![],
                r#"{"items":[{"track":null},{"is_local":true,"track":{"id":"","uri":"spotify:local:Artist:Album:Local+Song:120","name":"Local Song","is_local":true}},{"item":{"id":"t_real","uri":"spotify:track:t_real","name":"Real Track","duration_ms":200000}}],"total":13,"limit":3,"offset":10,"next":null}"#,
            ),
        ]);
        let api = SpotifyApi::new(transport, valid_token_manager("TOK")).with_retry_sleep(false);
        let page = api
            .fetch_playlist_tracks_positioned("pl_legacy", 3, 10)
            .unwrap();
        // Raw indices were 10 (null -> filtered), 11 (local -> kept with is_playable=false), 12 (playable)
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].position, 11);
        assert!(page.items[0].item.is_local());
        assert!(!page.items[0].item.is_playable);
        assert_eq!(page.items[1].position, 12);
        assert_eq!(page.items[1].item.id, "t_real");
        assert!(page.items[1].item.is_playable);

        let urls = api.transport().urls();
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/playlists/pl_legacy/items?"));
        assert!(urls[1].contains("/playlists/pl_legacy/tracks?"));
    }

    #[test]
    fn test_add_many_to_queue_retries_429_without_losing_order() {
        let transport = SequenceTransport::new(vec![
            resp(204, vec![], ""),
            // Second track hits 429 with Retry-After: 2, then succeeds
            resp(429, vec![("Retry-After", "2")], r#"{"error":{"status":429}}"#),
            resp(204, vec![], ""),
            resp(204, vec![], ""),
        ]);
        let api = SpotifyApi::new(transport, valid_token_manager("TOK")).with_retry_sleep(false);
        let uris = vec![
            "spotify:track:q1".to_string(),
            "spotify:track:q2".to_string(),
            "spotify:track:q3".to_string(),
        ];
        let (added, res) = api.add_many_to_queue(Some("dev1"), &uris);
        assert_eq!(added, 3);
        assert!(res.is_ok());
        assert_eq!(api.last_retry_after_secs(), 2);
        let urls = api.transport().urls();
        assert_eq!(urls.len(), 4);
        assert!(urls[0].contains("spotify%3Atrack%3Aq1"));
        assert!(urls[1].contains("spotify%3Atrack%3Aq2"));
        assert!(urls[2].contains("spotify%3Atrack%3Aq2"));
        assert!(urls[3].contains("spotify%3Atrack%3Aq3"));
    }

    #[test]
    fn test_batch_chunking_tracks_50_albums_20_and_cursor_has_more() {
        // CursorPagedItems::has_more must depend ONLY on `next.is_some()`, never `after`
        let cursor_done = CursorPagedItems::<Track> {
            items: vec![],
            total: Some(10),
            next: None,
            after: Some("1700000000".into()),
            before: None,
        };
        assert!(!cursor_done.has_more());
        let cursor_more = CursorPagedItems::<Track> {
            next: Some("https://api.spotify.com/v1/me/following?after=abc".into()),
            ..CursorPagedItems::default()
        };
        assert!(cursor_more.has_more());

        // 55 track IDs -> 2 chunked requests (40 + 15) on /me/library
        let track_ids_owned: Vec<String> = (0..55).map(|i| format!("t{}", i)).collect();
        let track_ids: Vec<&str> = track_ids_owned.iter().map(String::as_str).collect();
        let bools_40 = format!("[{}]", vec!["true"; 40].join(","));
        let bools_15 = format!("[{}]", vec!["false"; 15].join(","));
        let bools_5 = format!("[{}]", vec!["false"; 5].join(","));
        let transport_tracks = SequenceTransport::new(vec![
            resp(200, vec![], &bools_40),
            resp(200, vec![], &bools_15),
            resp(200, vec![], ""),
            resp(200, vec![], ""),
        ]);
        let api_t = SpotifyApi::new(transport_tracks, valid_token_manager("TOK"));
        let saved = api_t.check_saved_tracks(&track_ids).unwrap();
        assert_eq!(saved.len(), 55);
        assert!(saved[..40].iter().all(|&b| b));
        assert!(saved[40..].iter().all(|&b| !b));
        api_t.save_tracks(&track_ids).unwrap();
        let t_urls = api_t.transport().urls();
        assert_eq!(t_urls.len(), 4);
        assert!(t_urls[0].contains("t39") && !t_urls[0].contains("t40"));
        assert!(t_urls[1].contains("t40") && t_urls[1].contains("t54"));

        // 25 album IDs -> 2 chunked requests (20 + 5) using MAX_ALBUM_BATCH_IDS = 20
        let album_ids_owned: Vec<String> = (0..25).map(|i| format!("a{}", i)).collect();
        let album_ids: Vec<&str> = album_ids_owned.iter().map(String::as_str).collect();
        let bools_20 = format!("[{}]", vec!["true"; 20].join(","));
        let transport_albums = SequenceTransport::new(vec![
            resp(200, vec![], &bools_20),
            resp(200, vec![], &bools_5),
            resp(200, vec![], ""),
            resp(200, vec![], ""),
        ]);
        let api_a = SpotifyApi::new(transport_albums, valid_token_manager("TOK"));
        let saved_a = api_a.check_saved_albums(&album_ids).unwrap();
        assert_eq!(saved_a.len(), 25);
        assert!(saved_a[..20].iter().all(|&b| b));
        assert!(saved_a[20..].iter().all(|&b| !b));
        api_a.save_albums(&album_ids).unwrap();
        let a_urls = api_a.transport().urls();
        assert_eq!(a_urls.len(), 4);
        assert!(a_urls[0].contains("a19") && !a_urls[0].contains("a20"));
        assert!(a_urls[1].contains("a20") && a_urls[1].contains("a24"));
    }

    #[test]
    fn test_episode_metadata_and_artwork_in_playback_state_and_queue() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/me/player?additional_types=track,episode",
            200,
            vec![],
            br#"{
                "is_playing": true,
                "progress_ms": 12000,
                "currently_playing_type": "episode",
                "item": {
                    "type": "episode",
                    "id": "ep_now",
                    "uri": "spotify:episode:ep_now",
                    "name": "Rust on TV",
                    "duration_ms": 1800000,
                    "images": [{"url": "https://img/ep_cover.jpg", "width": 640, "height": 640}],
                    "show": {
                        "id": "sh1",
                        "uri": "spotify:show:sh1",
                        "name": "Systems Podcast",
                        "publisher": "LowLevel Studio",
                        "images": [{"url": "https://img/show_cover.jpg", "width": 300, "height": 300}]
                    }
                }
            }"#
            .to_vec(),
        );
        mock.stub(
            "/me/player/queue",
            200,
            vec![],
            br#"{
                "currently_playing": {
                    "type": "episode",
                    "id": "ep_now",
                    "uri": "spotify:episode:ep_now",
                    "name": "Rust on TV",
                    "duration_ms": 1800000,
                    "show": {
                        "id": "sh1",
                        "uri": "spotify:show:sh1",
                        "name": "Systems Podcast",
                        "publisher": "",
                        "images": [{"url": "https://img/show_fallback.jpg", "width": 300, "height": 300}]
                    }
                },
                "queue": [
                    {
                        "type": "episode",
                        "id": "ep_next",
                        "uri": "spotify:episode:ep_next",
                        "name": "Episode 2",
                        "duration_ms": 900000,
                        "audio_preview_url": "https://p.scdn.co/ep2",
                        "show": {
                            "id": "sh2",
                            "uri": "spotify:show:sh2",
                            "name": "Tech Deep Dive",
                            "publisher": "Tech Media",
                            "images": [{"url": "https://img/sh2.jpg", "width": 300, "height": 300}]
                        }
                    }
                ]
            }"#
            .to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK"));
        let state = api.get_playback_state().unwrap().unwrap();
        let cur = state.track.unwrap();
        assert_eq!(cur.id, "ep_now");
        assert_eq!(cur.album.name, "Systems Podcast");
        assert_eq!(cur.artists_display(), "LowLevel Studio");
        assert_eq!(cur.album.images[0].url, "https://img/ep_cover.jpg");

        let q = api.get_queue().unwrap();
        let q_cur = q.currently_playing.unwrap();
        // Empty publisher falls back to show.name; empty episode images falls back to show.images
        assert_eq!(q_cur.album.name, "Systems Podcast");
        assert_eq!(q_cur.artists_display(), "Systems Podcast");
        assert_eq!(q_cur.album.images[0].url, "https://img/show_fallback.jpg");

        assert_eq!(q.queue.len(), 1);
        assert_eq!(q.queue[0].id, "ep_next");
        assert_eq!(q.queue[0].album.name, "Tech Deep Dive");
        assert_eq!(q.queue[0].artists_display(), "Tech Media");
        assert_eq!(q.queue[0].album.images[0].url, "https://img/sh2.jpg");
        assert_eq!(q.queue[0].preview_url.as_deref(), Some("https://p.scdn.co/ep2"));
    }
    #[test]
    fn test_home_feed_resilient_on_403_404_and_populates_liked_and_saved_albums() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/me/player/recently-played",
            403,
            vec![],
            br#"{"error":{"status":403,"message":"Forbidden"}}"#.to_vec(),
        );
        mock.stub(
            "/me/top/tracks",
            404,
            vec![],
            br#"{"error":{"status":404,"message":"Not Found"}}"#.to_vec(),
        );
        mock.stub(
            "/me/top/artists",
            403,
            vec![],
            br#"{"error":{"status":403,"message":"Forbidden"}}"#.to_vec(),
        );
        mock.stub(
            "/me/playlists",
            200,
            vec![],
            br#"{"items":[{"id":"pl_u1","uri":"spotify:playlist:pl_u1","name":"Road Trip","owner":{"display_name":"Alex"},"images":[{"url":"https://img/pl1.jpg","width":300,"height":300}],"tracks":{"total":12}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/me/tracks",
            200,
            vec![],
            br#"{"items":[{"track":{"id":"t_like","uri":"spotify:track:t_like","name":"Liked Hit","artists":[{"id":"a1","name":"Artist"}],"album":{"id":"al1","name":"Alb","images":[{"url":"https://img/like.jpg","width":300,"height":300}]}}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/me/albums",
            200,
            vec![],
            br#"{"items":[{"album":{"id":"al_saved","uri":"spotify:album:al_saved","name":"Saved LP","artists":[{"id":"a1","name":"Artist"}],"images":[{"url":"https://img/al.jpg","width":300,"height":300}]}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK")).with_retry_sleep(false);
        let feed = api.fetch_home_feed().expect("resilient home feed");
        assert!(feed.hero.is_some());
        assert!(feed.shelves.iter().any(|s| s.id == "your_playlists"));
        assert!(feed.shelves.iter().any(|s| s.id == "liked_songs"));
        assert!(feed.shelves.iter().any(|s| s.id == "saved_albums"));
    }

    #[test]
    fn test_get_album_tracks_populates_album_cover_url_and_get_playlist_tracks() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/albums/al99/tracks",
            200,
            vec![],
            br#"{"items":[{"id":"t1","uri":"spotify:track:t1","name":"Track One","track_number":1,"duration_ms":210000,"artists":[{"id":"a1","name":"Band"}]}],"total":1,"limit":50,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/albums/al99",
            200,
            vec![],
            br#"{"id":"al99","uri":"spotify:album:al99","name":"Full Album","images":[{"url":"https://i.scdn.co/image/cover99","width":640,"height":640}],"artists":[{"id":"a1","name":"Band"}]}"#.to_vec(),
        );
        mock.stub(
            "/playlists/pl77/items",
            200,
            vec![],
            br#"{"items":[{"track":{"id":"pt1","uri":"spotify:track:pt1","name":"Pl Track","artists":[{"id":"a1","name":"Band"}],"album":{"id":"al1","name":"Alb","images":[{"url":"https://i.scdn.co/image/plcover","width":300,"height":300}]}}}],"total":1,"limit":50,"offset":0}"#.to_vec(),
        );

        let api = SpotifyApi::new(mock, valid_token_manager("TOK")).with_retry_sleep(false);
        let album_tracks = api.get_album_tracks("al99", 50, 0).expect("album tracks");
        assert_eq!(album_tracks.items.len(), 1);
        assert_eq!(album_tracks.items[0].album.id, "al99");
        assert_eq!(
            album_tracks.items[0].album.best_image_url(),
            Some("https://i.scdn.co/image/cover99")
        );

        let pl_tracks = api.get_playlist_tracks("pl77", 50, 0).expect("playlist tracks");
        assert_eq!(pl_tracks.items.len(), 1);
        assert_eq!(pl_tracks.items[0].id, "pt1");
    }

    #[test]
    fn test_home_feed_fetches_endpoints_in_parallel() {
        struct SlowTransport;
        impl HttpTransport for SlowTransport {
            fn execute(&self, _req: &HttpRequest) -> Result<HttpResponse> {
                thread::sleep(Duration::from_millis(35));
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: br#"{"items":[]}"#.to_vec(),
                })
            }
        }

        let api = SpotifyApi::new(SlowTransport, valid_token_manager("TOK"));
        let start = Instant::now();
        let _feed = api.fetch_home_feed().expect("parallel home feed");
        let elapsed = start.elapsed();
        // 6 sequential 35ms calls would take >= 210ms; parallel execution completes in ~35-90ms.
        assert!(
            elapsed < Duration::from_millis(160),
            "expected parallel home feed (<160ms), took {:?}",
            elapsed
        );
    }

    #[test]
    fn test_account_cache_roundtrip_cross_account_version_and_corrupt() {
        let root = std::env::temp_dir().join(format!(
            "spotirust-acct-cache-test-{}-{}",
            std::process::id(),
            now_epoch_secs()
        ));
        let _ = std::fs::remove_dir_all(&root);

        let feed = HomeFeed {
            hero: Some(ShortcutCard {
                id: "t1".into(),
                uri: "spotify:track:t1".into(),
                title: "Midnight City".into(),
                subtitle: "M83".into(),
                kind: ContentKind::Track,
                image_url: "https://i.scdn.co/image/hero".into(),
                accent_rgb: [29, 185, 84],
            }),
            shortcuts: vec![ShortcutCard {
                id: "liked".into(),
                uri: "spotify:collection:tracks".into(),
                title: "Liked Songs".into(),
                subtitle: "120 tracks".into(),
                kind: ContentKind::LikedSongs,
                image_url: String::new(),
                accent_rgb: [80, 56, 160],
            }],
            shelves: vec![HomeShelf {
                id: "recent".into(),
                title: "Recently Played".into(),
                items: vec![ShortcutCard {
                    id: "al1".into(),
                    uri: "spotify:album:al1".into(),
                    title: "Hurry Up".into(),
                    subtitle: "M83".into(),
                    kind: ContentKind::Album,
                    image_url: "https://i.scdn.co/image/al1".into(),
                    accent_rgb: [10, 20, 30],
                }],
            }],
            fetched_epoch_secs: 1_797_300_000,
        };
        let profile = UserProfile {
            id: "alice".into(),
            display_name: "Alice".into(),
            country: "MD".into(),
            product: "premium".into(),
            avatar_url: "https://i.scdn.co/image/alice".into(),
        };
        let playlists = vec![PlaylistSummary {
            id: "p1".into(),
            uri: "spotify:playlist:p1".into(),
            name: "Morning".into(),
            description: "Chill".into(),
            owner_name: "Alice".into(),
            total_tracks: 12,
            images: vec![spotirust_core::models::ImageRef {
                url: "https://i.scdn.co/image/p1".into(),
                width: 300,
                height: 300,
            }],
            collaborative: true,
        }];
        let albums = vec![AlbumSummary {
            id: "al1".into(),
            uri: "spotify:album:al1".into(),
            name: "Discovery".into(),
            release_date: "2001-03-12".into(),
            total_tracks: 14,
            images: vec![],
            artists: vec![ArtistSummary {
                id: "ar1".into(),
                uri: "spotify:artist:ar1".into(),
                name: "Daft Punk".into(),
            }],
        }];
        let artists = vec![ArtistSummary {
            id: "ar1".into(),
            uri: "spotify:artist:ar1".into(),
            name: "Daft Punk".into(),
        }];
        let shows = vec![ShowSummary {
            id: "sh1".into(),
            uri: "spotify:show:sh1".into(),
            name: "Tech Talk".into(),
            publisher: "Studio".into(),
            description: "Weekly".into(),
            total_episodes: 42,
            images: vec![],
        }];

        // Round-trip for owner account
        account_cache::save_home_feed(&root, "alice", &feed).unwrap();
        account_cache::save_user_profile(&root, "alice", &profile).unwrap();
        account_cache::save_playlists(&root, "alice", &playlists).unwrap();
        account_cache::save_albums(&root, "alice", &albums).unwrap();
        account_cache::save_artists(&root, "alice", &artists).unwrap();
        account_cache::save_shows(&root, "alice", &shows).unwrap();

        assert_eq!(account_cache::load_home_feed(&root, "alice"), Some(feed));
        assert_eq!(account_cache::load_user_profile(&root, "alice"), Some(profile));
        assert_eq!(account_cache::load_playlists(&root, "alice"), Some(playlists));
        assert_eq!(account_cache::load_albums(&root, "alice"), Some(albums));
        assert_eq!(account_cache::load_artists(&root, "alice"), Some(artists));
        assert_eq!(account_cache::load_shows(&root, "alice"), Some(shows));
        assert!(!root.join("home.json.tmp").exists());

        // Cross-account rejection
        assert_eq!(account_cache::load_home_feed(&root, "bob"), None);
        assert_eq!(account_cache::load_user_profile(&root, "bob"), None);
        assert_eq!(account_cache::load_playlists(&root, "bob"), None);

        // Version mismatch rejection
        std::fs::write(
            root.join("home.json"),
            br#"{"version":99,"account_id":"alice","data":{"hero":null,"shortcuts":[],"shelves":[],"fetched_epoch_secs":1}}"#,
        )
        .unwrap();
        assert_eq!(account_cache::load_home_feed(&root, "alice"), None);

        // Corrupt JSON recovery (returns None without panicking)
        std::fs::write(root.join("home.json"), br#"{"version":1,"account_id":"alice","#).unwrap();
        assert_eq!(account_cache::load_home_feed(&root, "alice"), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_home_feed_disk_hydration_and_atomic_save() {
        let root = std::env::temp_dir().join(format!(
            "spotirust-home-disk-hydrate-{}-{}",
            std::process::id(),
            now_epoch_secs()
        ));
        let _ = std::fs::remove_dir_all(&root);

        // 1. Cold fetch populates disk cache atomically
        let mock = MockHttpClient::new();
        mock.stub(
            "/me/player/recently-played",
            200,
            vec![],
            br#"{"items":[{"track":{"id":"t1","uri":"spotify:track:t1","name":"One More Time","artists":[{"id":"ar1","uri":"spotify:artist:ar1","name":"Daft Punk"}],"album":{"id":"al1","uri":"spotify:album:al1","name":"Discovery","images":[]}}}]}"#.to_vec(),
        );
        mock.stub("/me/top/tracks", 200, vec![], br#"{"items":[]}"#.to_vec());
        mock.stub("/me/top/artists", 200, vec![], br#"{"items":[]}"#.to_vec());
        mock.stub("/me/playlists", 200, vec![], br#"{"items":[],"next":null}"#.to_vec());
        mock.stub("/me/tracks", 200, vec![], br#"{"items":[]}"#.to_vec());
        mock.stub("/me/albums", 200, vec![], br#"{"items":[]}"#.to_vec());

        let api = SpotifyApi::new(mock, valid_token_manager("TOK")).with_cache_dir(&root);
        let built = api.fetch_home_feed_cached_disk("alice").expect("cold build");
        assert!(built.hero.is_some());
        assert!(root.join("home.json").exists());
        assert!(!root.join("home.json.tmp").exists());

        // 2. Restart with fresh SpotifyApi & failing transport hydrates directly from disk for "alice"
        struct FailingTransport;
        impl HttpTransport for FailingTransport {
            fn execute(&self, _req: &HttpRequest) -> Result<HttpResponse> {
                Err(Error::Network("should not hit network on disk hydrate".into()))
            }
        }
        let api_restarted =
            SpotifyApi::new(FailingTransport, valid_token_manager("TOK")).with_cache_dir(&root);
        let hydrated = api_restarted
            .fetch_home_feed_cached_disk("alice")
            .expect("disk hydrate");
        assert_eq!(hydrated.hero, built.hero);

        // 2b. Pure disk-only load_cached_home_feed hits disk for owner and returns None on miss/cross-account without network
        assert_eq!(api_restarted.load_cached_home_feed("alice"), Some(built.clone()));

        // 3. Cross-account restart ("bob") ignores alice's disk snapshot: pure disk-only returns None (no network),
        // while fetch_home_feed_cached_disk falls back to network.
        let api_bob =
            SpotifyApi::new(FailingTransport, valid_token_manager("TOK")).with_cache_dir(&root);
        assert_eq!(api_bob.load_cached_home_feed("bob"), None);
        assert!(api_bob.fetch_home_feed_cached_disk("bob").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_home_feed_single_flight_coalescing() {
        use std::sync::atomic::AtomicUsize;

        struct CountingSlowTransport {
            calls: AtomicUsize,
        }
        impl HttpTransport for CountingSlowTransport {
            fn execute(&self, _req: &HttpRequest) -> Result<HttpResponse> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(45));
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: br#"{"items":[]}"#.to_vec(),
                })
            }
        }

        let api = Arc::new(SpotifyApi::new(
            CountingSlowTransport {
                calls: AtomicUsize::new(0),
            },
            valid_token_manager("TOK"),
        ));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let api_ref = Arc::clone(&api);
            handles.push(thread::spawn(move || api_ref.fetch_home_feed()));
        }
        for h in handles {
            let res = h.join().expect("thread join");
            assert!(res.is_ok(), "coalesced fetch should succeed");
        }

        // 1 leader executes 6 endpoints; 3 concurrent waiters coalesce on Condvar (6 calls, NOT 24).
        let total_calls = api.transport().calls.load(Ordering::SeqCst);
        assert_eq!(
            total_calls, 6,
            "expected single-flight coalescing (6 HTTP calls), got {}",
            total_calls
        );
    }

    #[test]
    fn test_liked_tracks_account_cache_roundtrip_cap_and_isolation() {
        let root = std::env::temp_dir().join(format!(
            "spotirust-liked-cache-{}-{}",
            std::process::id(),
            now_epoch_secs()
        ));
        let _ = std::fs::remove_dir_all(&root);

        let tracks: Vec<Track> = (0..225)
            .map(|i| Track {
                id: format!("tr{}", i),
                uri: format!("spotify:track:tr{}", i),
                name: format!("Track {}", i),
                artists: vec![ArtistSummary {
                    id: "ar1".into(),
                    uri: "spotify:artist:ar1".into(),
                    name: "Daft Punk".into(),
                }],
                album: AlbumSummary {
                    id: "al1".into(),
                    uri: "spotify:album:al1".into(),
                    name: "Discovery".into(),
                    release_date: "2001-03-12".into(),
                    total_tracks: 14,
                    images: vec![],
                    artists: vec![],
                },
                duration_ms: 180_000 + i,
                explicit: i % 2 == 0,
                is_playable: true,
                preview_url: if i == 0 {
                    Some("https://p.scdn.co/mp3-preview/0".into())
                } else {
                    None
                },
                track_number: i + 1,
                liked: true,
            })
            .collect();

        let api = SpotifyApi::new(MockHttpClient::new(), valid_token_manager("TOK"))
            .with_cache_dir(&root);
        api.save_cached_liked_tracks("alice", &tracks);
        assert!(root.join("liked.json").exists());
        assert!(!root.join("liked.json.tmp").exists());

        // Capped at 200 tracks and lossless for the first 200
        let loaded = api
            .load_cached_liked_tracks("alice")
            .expect("liked tracks should load for owner");
        assert_eq!(loaded.len(), account_cache::MAX_CACHED_LIKED_TRACKS);
        assert_eq!(loaded[0], tracks[0]);
        assert_eq!(loaded[199], tracks[199]);

        // Cross-account rejection
        assert_eq!(api.load_cached_liked_tracks("bob"), None);

        // Clearing removes liked.json cleanly
        account_cache::clear_account_cache(&root);
        assert!(!root.join("liked.json").exists());
        assert_eq!(api.load_cached_liked_tracks("alice"), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_artist_page_api_dedup_fallbacks_and_follow() {
        let transport = SequenceTransport::new(vec![
            // 1. get_artist
            resp(
                200,
                vec![],
                r#"{"id":"art1","uri":"spotify:artist:art1","name":"Daft Punk","followers":{"total":10500000},"popularity":84,"genres":["french house"],"images":[{"url":"https://i.scdn.co/1000","width":1000,"height":667},{"url":"https://i.scdn.co/300","width":300,"height":300}]}"#,
            ),
            // 2. get_artist_top_tracks: first call with market=from_token returns 400 -> fallback without market
            resp(400, vec![], r#"{"error":{"status":400,"message":"Invalid market"}}"#),
            resp(
                200,
                vec![],
                r#"{"tracks":[{"id":"t1","uri":"spotify:track:t1","name":"One More Time","duration_ms":320000,"artists":[{"id":"art1","name":"Daft Punk"}],"album":{"id":"al1","name":"Discovery"}}]}"#,
            ),
            // 3. /artists/art1/albums?include_groups=album,single,appears_on&limit=50 with duplicate names
            resp(
                200,
                vec![],
                r#"{"items":[
                    {"id":"a1","uri":"spotify:album:a1","name":"Discovery","album_group":"album","album_type":"album","release_date":"2001-03-12","total_tracks":14},
                    {"id":"a1_dup","uri":"spotify:album:a1_dup","name":"  discovery ","album_group":"album","album_type":"album","release_date":"2001-03-12","total_tracks":14},
                    {"id":"s1","uri":"spotify:album:s1","name":"Get Lucky","album_group":"single","album_type":"single","release_date":"2013-04-19","total_tracks":1},
                    {"id":"ap1","uri":"spotify:album:ap1","name":"Starboy","album_group":"appears_on","album_type":"album","release_date":"2016-11-25","total_tracks":18}
                ],"total":4,"limit":50,"offset":0,"next":null}"#,
            ),
            // 4. get_related_artists returns 403 -> graceful empty Vec
            resp(403, vec![], r#"{"error":{"status":403,"message":"Forbidden"}}"#),
            // 5. is_following_artist -> /me/library/contains returns [true]
            resp(200, vec![], r#"[true]"#),
            // 6. set_following_artist(false) -> DELETE /me/library
            resp(200, vec![], r#"{}"#),
            // 7. get_artist_albums standalone dedup check
            resp(
                200,
                vec![],
                r#"{"items":[
                    {"id":"a2","uri":"spotify:album:a2","name":"Homework","release_date":"1997-01-20","total_tracks":16},
                    {"id":"a2b","uri":"spotify:album:a2b","name":"HOMEWORK","release_date":"1997-01-20","total_tracks":16}
                ],"total":2,"limit":20,"offset":0,"next":null}"#,
            ),
        ]);

        let api = SpotifyApi::new(transport, valid_token_manager("TOK"));
        let page = api.fetch_artist_page("art1").expect("fetch_artist_page failed");
        assert_eq!(page.artist.name, "Daft Punk");
        assert_eq!(page.artist.best_image_url(), Some("https://i.scdn.co/300"));
        assert_eq!(page.top_tracks.len(), 1);
        assert_eq!(page.top_tracks[0].name, "One More Time");
        assert_eq!(page.albums.len(), 1);
        assert_eq!(page.albums[0].name, "Discovery");
        assert_eq!(page.singles.len(), 1);
        assert_eq!(page.singles[0].name, "Get Lucky");
        assert_eq!(page.appears_on.len(), 1);
        assert_eq!(page.appears_on[0].name, "Starboy");
        assert!(page.related_artists.is_empty());
        assert!(page.is_following);

        api.set_following_artist("art1", false)
            .expect("unfollow failed");
        let deduped = api
            .get_artist_albums("art1", "album", 20)
            .expect("get_artist_albums failed");
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].id, "a2");

        let reqs = api.transport().recorded();
        assert!(reqs[1].url.ends_with("/artists/art1/top-tracks?market=from_token"));
        assert!(reqs[2].url.ends_with("/artists/art1/top-tracks"));
        assert!(reqs[4].url.ends_with("/artists/art1/related-artists"));
    }

    #[test]
    fn test_playlist_add_and_remove_track_endpoints() {
        let transport = SequenceTransport::new(vec![
            resp(201, vec![], r#"{"snapshot_id":"snap1"}"#),
            resp(200, vec![], r#"{"snapshot_id":"snap2"}"#),
        ]);

        let api = SpotifyApi::new(transport, valid_token_manager("TOK"));
        api.add_track_to_playlist("pl_123", "spotify:track:abc")
            .expect("add_track_to_playlist failed");
        api.remove_track_from_playlist("pl_123", "spotify:track:abc")
            .expect("remove_track_from_playlist failed");

        let reqs = api.transport().recorded();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].method, HttpMethod::Post);
        assert!(reqs[0].url.ends_with("/playlists/pl_123/tracks"));
        let add_body = String::from_utf8(reqs[0].body.clone().unwrap_or_default()).unwrap();
        assert_eq!(add_body, r#"{"uris":["spotify:track:abc"]}"#);

        assert_eq!(reqs[1].method, HttpMethod::Delete);
        assert!(reqs[1].url.ends_with("/playlists/pl_123/tracks"));
        let rm_body = String::from_utf8(reqs[1].body.clone().unwrap_or_default()).unwrap();
        assert_eq!(rm_body, r#"{"tracks":[{"uri":"spotify:track:abc"}]}"#);
    }

    #[test]
    fn artist_radio_and_bare_track_radio_resolve_without_seed_artist_error() {
        let transport = SequenceTransport::new(vec![
            // Artist radio: /recommendations -> 404, /artists/art5/top-tracks -> 200, /artists/art5/related-artists -> 404
            resp(404, vec![], "{}"),
            resp(
                200,
                vec![],
                r#"{"tracks":[{"id":"t1","uri":"spotify:track:t1","name":"Top One","duration_ms":180000,"artists":[{"id":"art5","name":"5opka"}],"album":{"id":"al1","name":"Al1","images":[{"url":"https://i.scdn.co/a1","width":300,"height":300}]}}]}"#,
            ),
            resp(404, vec![], "{}"),
            // Bare track radio: /recommendations -> 404, /tracks/t_bare -> 200, /artists/art5/top-tracks -> 200, /artists/art5/related-artists -> 404
            resp(404, vec![], "{}"),
            resp(
                200,
                vec![],
                r#"{"id":"t_bare","uri":"spotify:track:t_bare","name":"Bare Track","duration_ms":200000,"artists":[{"id":"art5","name":"5opka"}],"album":{"id":"al1","name":"Al1","images":[]}}"#,
            ),
            resp(
                200,
                vec![],
                r#"{"tracks":[{"id":"t1","uri":"spotify:track:t1","name":"Top One","duration_ms":180000,"artists":[{"id":"art5","name":"5opka"}],"album":{"id":"al1","name":"Al1","images":[]}}]}"#,
            ),
            resp(404, vec![], "{}"),
        ]);

        let api = SpotifyApi::new(transport, valid_token_manager("TOK"));

        let mut ar_album = AlbumSummary::default();
        ar_album.images.push(spotirust_core::models::ImageRef {
            url: "https://i.scdn.co/art5".into(),
            width: 300,
            height: 300,
        });
        let artist_seed = Track {
            id: "art5".into(),
            uri: "spotify:artist:art5".into(),
            name: "5opka".into(),
            album: ar_album,
            ..Track::default()
        };
        let ar_station = api
            .fetch_track_radio(&artist_seed)
            .expect("artist radio should succeed via fallback");
        assert_eq!(ar_station.title, "5opka Radio");
        assert_eq!(ar_station.tracks.len(), 1);
        assert_eq!(ar_station.tracks[0].id, "t1");

        let bare_seed = Track {
            id: "t_bare".into(),
            uri: "spotify:track:t_bare".into(),
            ..Track::default()
        };
        let tr_station = api
            .fetch_track_radio(&bare_seed)
            .expect("bare track radio should resolve artist via GET /tracks/{id}");
        assert_eq!(tr_station.title, "Bare Track Radio");
        assert_eq!(tr_station.tracks.len(), 1);
        assert_eq!(tr_station.tracks[0].id, "t1");
    }

    #[test]
    fn quota_exhausted_triggers_cooldown_and_short_circuits_next_request() {
        let transport = SequenceTransport::new(vec![resp(
            429,
            vec![("Retry-After".into(), "30".into())],
            r#"{"error":{"status":429,"message":"Too Many Requests","reason":"QUOTA_EXCEEDED"}}"#,
        )]);
        let api = SpotifyApi::new(transport, valid_token_manager("TOK"));

        let err1 = api
            .get_me()
            .expect_err("first call should hit 429 QUOTA_EXCEEDED");
        assert!(matches!(err1, Error::QuotaExhausted), "got: {:?}", err1);
        assert!(api.is_quota_exhausted_cooling());
        assert_eq!(api.transport().recorded().len(), 1);

        // Second call during cooldown must short-circuit with 0 additional HTTP requests.
        let err2 = api
            .get_me()
            .expect_err("second call should short-circuit");
        assert!(matches!(err2, Error::QuotaExhausted), "got: {:?}", err2);
        assert_eq!(api.transport().recorded().len(), 1);
    }

    #[test]
    fn account_cache_freshness_helpers_respect_ttl() {
        let dir = std::env::temp_dir().join(format!(
            "spotirust_fresh_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let acct = "u1";

        assert!(!account_cache::is_profile_fresh(&dir, 900));
        assert!(!account_cache::is_home_fresh(&dir, 900));
        assert!(!account_cache::is_library_fresh(&dir, 900));
        assert!(!account_cache::is_liked_fresh(&dir, 900));

        account_cache::save_user_profile(
            &dir,
            acct,
            &UserProfile {
                id: "u1".into(),
                display_name: "Tester".into(),
                ..UserProfile::default()
            },
        )
        .unwrap();
        account_cache::save_home_feed(&dir, acct, &HomeFeed::default()).unwrap();
        account_cache::save_playlists(
            &dir,
            acct,
            &[PlaylistSummary {
                id: "p1".into(),
                uri: "spotify:playlist:p1".into(),
                name: "Mix".into(),
                ..PlaylistSummary::default()
            }],
        )
        .unwrap();
        account_cache::save_liked_tracks(
            &dir,
            acct,
            &[Track {
                id: "t1".into(),
                uri: "spotify:track:t1".into(),
                name: "Track 1".into(),
                ..Track::default()
            }],
        )
        .unwrap();

        assert!(account_cache::is_profile_fresh(&dir, 900));
        assert!(account_cache::is_home_fresh(&dir, 900));
        assert!(account_cache::is_library_fresh(&dir, 900));
        assert!(account_cache::is_liked_fresh(&dir, 900));
        assert!(!account_cache::is_home_fresh(&dir, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
