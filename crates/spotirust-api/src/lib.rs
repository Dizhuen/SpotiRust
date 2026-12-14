//! Zero-dependency Spotify Web API client for SpotiRust (LG webOS 3.5, `rustc 1.63.0`).
//!
//! Incorporates battle-tested Spotifast patterns:
//! - Single-flight 401 auto-refresh & account-generation guard via `TokenManager`
//! - Client-wide shared 429 `Retry-After` cooldown (capped at 30s, max 3 retries) + `QUOTA_EXCEEDED`
//! - 1 automatic retry on `500..=504` for idempotent `GET` requests
//! - Resilient JSON parsing with null-playlist filtering & 2026 `item`/`track` compatibility
//! - Home feed combining recently played, top tracks/artists, new releases, Made for you,
//!   and Your top mixes (English + Russian) with 10-minute cache & cross-account generation guard
//! - Track Radio with automatic fallback to artist top tracks + related artists on 404/403
//! - Adaptive playback polling scheduler (`polling::PollingScheduler`)

pub mod parser;
pub mod polling;

use spotirust_auth::{now_epoch_secs, TokenManager};
use spotirust_core::error::{Error, Result};
use spotirust_core::http::{url_encode, HttpMethod, HttpRequest, HttpTransport, QueryBuilder};
use spotirust_core::json::JsonValue;
use spotirust_core::models::{
    AlbumSummary, ArtistSummary, ConnectDevice, ContentKind, HomeFeed, HomeShelf, PlaybackState,
    PlaylistSummary, RadioStation, RepeatMode, SearchResults, ShortcutCard, ShowSummary, Track,
    UserProfile,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
pub const MAX_RETRY_AFTER_SECS: u64 = 30;
pub const MAX_RATE_LIMIT_RETRIES: u32 = 3;
pub const HOME_CACHE_TTL_SECS: u64 = 600;
pub const MAX_SEARCH_OFFSET: u32 = 1000;
pub const DEFAULT_DEV_SEARCH_LIMIT: u32 = 10;
pub const SERVER_ERROR_RETRY_DELAY: Duration = Duration::from_millis(800);
/// Spotify DJ context URI that cannot be played as a standard playlist (Spotifast pattern).
pub const UNSUPPORTED_DJ_URI: &str = "spotify:playlist:37i9dQZF1EYkqdzj48dyYq";

/// Generic paginated response slice returned by Spotify collection endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PagedItems<T> {
    pub items: Vec<T>,
    pub total: u32,
    pub limit: u32,
    pub offset: u32,
    pub next: Option<String>,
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

struct CachedHome {
    generation: u64,
    feed: HomeFeed,
}

/// Authenticated Spotify Web API client parameterized over any [`HttpTransport`].
pub struct SpotifyApi<T: HttpTransport> {
    transport: T,
    tokens: Arc<TokenManager>,
    base_url: String,
    home_cache: Mutex<Option<CachedHome>>,
    cooldown_until: Mutex<Option<Instant>>,
    retry_sleep_enabled: bool,
    last_retry_after_secs: AtomicU64,
}

impl<T: HttpTransport> SpotifyApi<T> {
    pub fn new(transport: T, tokens: Arc<TokenManager>) -> Self {
        Self {
            transport,
            tokens,
            base_url: SPOTIFY_API_BASE.to_string(),
            home_cache: Mutex::new(None),
            cooldown_until: Mutex::new(None),
            retry_sleep_enabled: true,
            last_retry_after_secs: AtomicU64::new(0),
        }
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
        *guard = None;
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
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else if path.starts_with('/') {
            format!("{}{}", self.base_url, path)
        } else {
            format!("{}/{}", self.base_url, path)
        };

        let (mut token, mut gen) = self.tokens.ensure_valid_token(&self.transport)?;
        let mut auth_retried = false;
        let mut server_retried = false;
        let mut rate_limit_retries: u32 = 0;

        loop {
            self.wait_for_cooldown();

            let mut req = match method {
                HttpMethod::Get => HttpRequest::get(&url),
                HttpMethod::Post => match body {
                    Some(v) => HttpRequest::post_json(&url, v.to_json_string()),
                    None => HttpRequest::post(&url, Vec::new()),
                },
                HttpMethod::Put => match body {
                    Some(v) => HttpRequest::put_json(&url, v.to_json_string()),
                    None => HttpRequest::put(&url, None),
                },
                HttpMethod::Delete => {
                    let r = HttpRequest::delete(&url);
                    match body {
                        Some(v) => r
                            .with_body(v.to_json_string().into_bytes())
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
                let text = resp.text().unwrap_or_default();
                let (_, reason) = parser::parse_api_error(&text);
                if reason.as_deref() == Some("QUOTA_EXCEEDED") || text.contains("QUOTA_EXCEEDED") {
                    return Err(Error::QuotaExhausted);
                }
                let raw_wait = resp.retry_after_secs().unwrap_or(1);
                let wait_secs = raw_wait.min(MAX_RETRY_AFTER_SECS);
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
            if method == HttpMethod::Get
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
                let text = resp.text()?;
                if text.trim().is_empty() {
                    return Ok(JsonValue::Null);
                }
                if method != HttpMethod::Get {
                    return match JsonValue::parse(&text) {
                        Ok(val) => Ok(val),
                        Err(_) => Ok(JsonValue::Null),
                    };
                }
                return JsonValue::parse(&text);
            }

            let text = resp.text().unwrap_or_default();
            let (msg, _) = parser::parse_api_error(&text);
            return Err(Error::HttpStatus {
                status: resp.status,
                body: msg.unwrap_or(text),
            });
        }
    }

    // ========================================================================
    // Identity
    // ========================================================================

    pub fn get_me(&self) -> Result<UserProfile> {
        let json = self.request_json(HttpMethod::Get, "/me", None)?;
        Ok(parser::parse_user_profile(&json))
    }

    // ========================================================================
    // Home Recommendations + 10-min Cache + Cross-Account Generation Guard
    // ========================================================================

    /// Fetches the personalized Home feed, serving a 10-minute in-memory cache
    /// and falling back to stale cached data if a refresh fails.
    pub fn fetch_home_feed(&self) -> Result<HomeFeed> {
        self.fetch_home_feed_force(false)
    }

    pub fn fetch_home_feed_force(&self, force_refresh: bool) -> Result<HomeFeed> {
        let start_gen = self.tokens.generation();
        let now = now_epoch_secs();

        let stale_fallback: Option<HomeFeed> = {
            let guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(entry) if entry.generation == start_gen => {
                    let age = now.saturating_sub(entry.feed.fetched_epoch_secs);
                    if !force_refresh && age < HOME_CACHE_TTL_SECS {
                        return Ok(entry.feed.clone());
                    }
                    Some(entry.feed.clone())
                }
                _ => None,
            }
        };

        match self.build_home_feed(now) {
            Ok(feed) => {
                // Re-check account generation AFTER network calls so an account switch or
                // sign_out() mid-fetch NEVER poisons the new account's home_cache.
                if self.tokens.generation() != start_gen {
                    return Err(Error::SignInExpired);
                }
                let mut guard = self.home_cache.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(CachedHome {
                    generation: start_gen,
                    feed: feed.clone(),
                });
                Ok(feed)
            }
            Err(err) => {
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
        let mut any_success = false;
        let mut last_err: Option<Error> = None;

        // 1. Recently played
        let recent_tracks = match self.request_json(
            HttpMethod::Get,
            "/me/player/recently-played?limit=20",
            None,
        ) {
            Ok(json) => {
                any_success = true;
                parse_recently_played(&json)
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        // 2. Top tracks
        let top_tracks = match self.request_json(
            HttpMethod::Get,
            "/me/top/tracks?limit=20&time_range=short_term",
            None,
        ) {
            Ok(json) => {
                any_success = true;
                parse_items_array(&json, parser::parse_track)
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        // 3. Top artists
        let top_artists = match self.request_json(
            HttpMethod::Get,
            "/me/top/artists?limit=20&time_range=short_term",
            None,
        ) {
            Ok(json) => {
                any_success = true;
                parse_items_array(&json, parser::parse_artist_summary)
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        // 4. New releases
        let new_releases = match self.request_json(
            HttpMethod::Get,
            "/browse/new-releases?limit=20",
            None,
        ) {
            Ok(json) => {
                any_success = true;
                match json.get("albums") {
                    Some(albums_obj) => parse_items_array(albums_obj, parser::parse_album_summary),
                    None => Vec::new(),
                }
            }
            Err(e) => {
                if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                    return Err(e);
                }
                last_err = Some(e);
                Vec::new()
            }
        };

        // 5. Made for you + Your top mixes discovery (paginate up to 2 pages = 100 playlists)
        let mut made_for_you: Vec<PlaylistSummary> = Vec::new();
        let mut top_mixes: Vec<PlaylistSummary> = Vec::new();
        let mut seen_pl_ids: HashSet<String> = HashSet::new();

        for page_idx in 0..2u32 {
            let offset = page_idx * 50;
            match self.fetch_playlists(50, offset) {
                Ok(page) => {
                    any_success = true;
                    let has_more = page.next.is_some() || (page.items.len() == 50 && page.total > offset + 50);
                    for pl in page.items {
                        if pl.uri == UNSUPPORTED_DJ_URI || !seen_pl_ids.insert(pl.id.clone()) {
                            continue;
                        }
                        if is_made_for_you_playlist(&pl) {
                            made_for_you.push(pl);
                        } else if is_top_mix_playlist(&pl) {
                            top_mixes.push(pl);
                        }
                    }
                    if !has_more {
                        break;
                    }
                }
                Err(e) => {
                    if matches!(e, Error::SignInExpired | Error::QuotaExhausted) {
                        return Err(e);
                    }
                    last_err = Some(e);
                    break;
                }
            }
        }

        if !any_success {
            return Err(last_err.unwrap_or_else(|| {
                Error::Network("All Home feed endpoints failed".into())
            }));
        }

        // Build shortcuts (up to 8): Liked Songs + Made for you + recent tracks
        let mut shortcuts: Vec<ShortcutCard> = Vec::new();
        shortcuts.push(ShortcutCard {
            id: "liked_songs".into(),
            uri: "spotify:collection:tracks".into(),
            title: "Liked Songs".into(),
            subtitle: "Your library".into(),
            kind: ContentKind::LikedSongs,
            image_url: String::new(),
            accent_rgb: [80, 56, 160],
        });
        for pl in made_for_you.iter().take(4) {
            shortcuts.push(playlist_to_card(pl));
        }
        for t in recent_tracks.iter() {
            if shortcuts.len() >= 8 {
                break;
            }
            shortcuts.push(track_to_card(t));
        }

        let mut shelves: Vec<HomeShelf> = Vec::new();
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
        if !top_artists.is_empty() {
            shelves.push(HomeShelf {
                id: "top_artists".into(),
                title: "Top artists".into(),
                items: top_artists.iter().map(artist_to_card).collect(),
            });
        }
        if !new_releases.is_empty() {
            shelves.push(HomeShelf {
                id: "new_releases".into(),
                title: "New releases".into(),
                items: new_releases.iter().map(album_to_card).collect(),
            });
        }

        let hero = made_for_you
            .first()
            .map(playlist_to_card)
            .or_else(|| top_tracks.first().map(track_to_card))
            .or_else(|| recent_tracks.first().map(track_to_card));

        Ok(HomeFeed {
            hero,
            shortcuts,
            shelves,
            fetched_epoch_secs: now_epoch,
        })
    }

    // ========================================================================
    // Library
    // ========================================================================

    pub fn fetch_liked_songs(&self, limit: u32, offset: u32) -> Result<PagedItems<Track>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/tracks?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, |entry| {
            let mut track = entry.get("track").and_then(parser::parse_track)?;
            track.liked = true;
            Some(track)
        }))
    }

    pub fn fetch_playlists(&self, limit: u32, offset: u32) -> Result<PagedItems<PlaylistSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/playlists?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_playlist_summary))
    }

    pub fn fetch_saved_albums(&self, limit: u32, offset: u32) -> Result<PagedItems<AlbumSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/albums?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, |entry| {
            entry.get("album").and_then(parser::parse_album_summary)
        }))
    }

    pub fn fetch_followed_artists(&self, limit: u32) -> Result<Vec<ArtistSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/following?type=artist&limit={}", lim);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        match json.get("artists") {
            Some(obj) => Ok(parse_items_array(obj, parser::parse_artist_summary)),
            None => Ok(Vec::new()),
        }
    }

    pub fn fetch_saved_shows(&self, limit: u32, offset: u32) -> Result<PagedItems<ShowSummary>> {
        let lim = limit.max(1).min(50);
        let path = format!("/me/shows?limit={}&offset={}", lim, offset);
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, |entry| {
            entry.get("show").and_then(parser::parse_show_summary)
        }))
    }

    pub fn fetch_playlist_tracks(
        &self,
        playlist_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        let lim = limit.max(1).min(100);
        let path = format!(
            "/playlists/{}/tracks?limit={}&offset={}",
            url_encode(playlist_id),
            lim,
            offset
        );
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_playlist_track_item))
    }

    pub fn fetch_album_tracks(
        &self,
        album_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<PagedItems<Track>> {
        let lim = limit.max(1).min(50);
        let path = format!(
            "/albums/{}/tracks?limit={}&offset={}",
            url_encode(album_id),
            lim,
            offset
        );
        let json = self.request_json(HttpMethod::Get, &path, None)?;
        Ok(parse_paged(&json, parser::parse_track))
    }

    pub fn set_track_liked(&self, track_id: &str, liked: bool) -> Result<()> {
        let path = format!("/me/tracks?ids={}", url_encode(track_id));
        let method = if liked {
            HttpMethod::Put
        } else {
            HttpMethod::Delete
        };
        self.request_json(method, &path, None)?;
        Ok(())
    }

    // ========================================================================
    // Search (with Dev Mode limit default & SearchGeneration cancellation)
    // ========================================================================

    /// Executes a Spotify search. Passing `limit == 0` uses the Spotify Dev Mode default (`10`),
    /// while explicit caller limits are clamped to `1..=50`.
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
            "track,artist,album,playlist,show".to_string()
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

    // ========================================================================
    // Track Radio (with automatic 404/403 fallback & fatal error propagation)
    // ========================================================================

    pub fn fetch_track_radio(&self, seed_track: &Track) -> Result<RadioStation> {
        if seed_track.id.trim().is_empty() {
            return Err(Error::InvalidInput("Seed track ID is empty".into()));
        }
        let path = format!(
            "/recommendations?seed_tracks={}&limit=30",
            url_encode(&seed_track.id)
        );
        let tracks = match self.request_json(HttpMethod::Get, &path, None) {
            Ok(json) => parse_tracks_array(json.get("tracks")),
            Err(Error::HttpStatus { status, .. }) if status == 404 || status == 403 => {
                self.fetch_track_radio_fallback(seed_track)?
            }
            Err(e) => return Err(e),
        };

        Ok(RadioStation {
            seed_uri: seed_track.uri.clone(),
            title: format!("{} Radio", seed_track.name),
            subtitle: seed_track.artists_display(),
            image_url: seed_track
                .album
                .best_image_url()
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

        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(seed_track.id.clone());
        let mut combined: Vec<Track> = Vec::new();

        // 1. Seed artist's top tracks (propagate SignInExpired / QuotaExhausted / RateLimited)
        let top_path = format!(
            "/artists/{}/top-tracks?market=from_token",
            url_encode(artist_id)
        );
        match self.request_json(HttpMethod::Get, &top_path, None) {
            Ok(json) => {
                for t in parse_tracks_array(json.get("tracks")) {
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
                    let r_top = format!(
                        "/artists/{}/top-tracks?market=from_token",
                        url_encode(&rel_artist.id)
                    );
                    match self.request_json(HttpMethod::Get, &r_top, None) {
                        Ok(r_json) => {
                            for t in parse_tracks_array(r_json.get("tracks")) {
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

    pub fn add_to_queue(&self, device_id: Option<&str>, uri: &str) -> Result<()> {
        let path = QueryBuilder::new()
            .param("uri", uri)
            .param_opt("device_id", device_id)
            .build_url("/me/player/queue");
        self.request_json(HttpMethod::Post, &path, None)?;
        Ok(())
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

    let mut items = Vec::new();
    if let Some(arr) = val.get("items").and_then(JsonValue::as_array) {
        for entry in arr {
            if let Some(parsed) = f(entry) {
                items.push(parsed);
            }
        }
    }

    PagedItems {
        items,
        total,
        limit,
        offset,
        next,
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
    let mut seen = HashSet::new();
    let mut out = Vec::new();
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
        image_url: pl.images.first().map(|i| i.url.clone()).unwrap_or_default(),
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
    let subtitle = a
        .artists
        .iter()
        .map(|ar| ar.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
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
        assert!(api.home_cache.lock().unwrap().is_none());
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
        assert_eq!(api_q.fetch_track_radio(&seed).unwrap_err(), Error::QuotaExhausted);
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
        write_mock.stub("/me/tracks?ids=", 200, vec![], Vec::new());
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
            br#"{"artists":{"items":[{"id":"ar1","uri":"spotify:artist:ar1","name":"Daft Punk"}]}}"#.to_vec(),
        );
        mock.stub(
            "/me/shows?limit=",
            200,
            vec![],
            br#"{"items":[{"show":{"id":"sh1","uri":"spotify:show:sh1","name":"Tech Pod","publisher":"Studio","total_episodes":50}}],"total":1,"limit":20,"offset":0}"#.to_vec(),
        );
        mock.stub(
            "/playlists/pl9/tracks",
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

        let shows = api.fetch_saved_shows(20, 0).unwrap();
        assert_eq!(shows.items[0].total_episodes, 50);

        let pl_tracks = api.fetch_playlist_tracks("pl9", 50, 0).unwrap();
        assert_eq!(pl_tracks.items.len(), 2);
        assert_eq!(pl_tracks.items[0].id, "p1");
        assert_eq!(pl_tracks.items[1].id, "p2");

        let al_tracks = api.fetch_album_tracks("al1", 50, 0).unwrap();
        assert_eq!(al_tracks.items[0].track_number, 1);
    }
}
