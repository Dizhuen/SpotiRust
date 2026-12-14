//! Zero-dependency synced lyrics engine for SpotiRust.
//!
//! Supports:
//! - Spotify `color-lyrics` JSON parsing (`LINE_SYNCED` sorted by `start_ms` and `UNSYNCED`)
//! - LRC `[mm:ss.xx]` / `[mm:ss.xxx]` parsing with multi-timestamp lines and sorting
//! - O(log n) `active_line` binary search (`rustc 1.63.0`-compatible)
//! - `LyricsFetcher<T: HttpTransport>` with SHA-256 disk cache (30d positive TTL, 7d negative TTL,
//!   stale outage fallback via `previously_found`, 512 KB read cap, 200-file pruning),
//!   exact LRCLIB `/get` -> `/search?artist_name=...&track_name=...` ranked by duration drift
//!   `<= 30.0s`, `Retry-After` preservation capped at 5s (max 3 retries), and `LOOKUP_TIMEOUT = 20s`.

pub mod cache;

use cache::CacheLookup;
use spotirust_core::error::{Error, Result};
use spotirust_core::http::{HttpRequest, HttpResponse, HttpTransport, QueryBuilder};
use spotirust_core::json::JsonValue;
use spotirust_core::models::{LyricLine, Lyrics};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

pub const LRCLIB_API_BASE: &str = "https://lrclib.net/api";
pub const MAX_DRIFT_SECS: f64 = 30.0;
pub const RATE_LIMIT_RETRIES: u32 = 3;
pub const SERVICE_RETRIES: u32 = 1;
pub const MAX_RETRY_AFTER_SECS: u64 = 5;
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT_MS: u64 = 5_000;

/// Track metadata used for lyrics lookup and cache keying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricsQuery {
    pub track_id: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: u32,
}

/// Returns the index of the active lyric line at `position_ms` using O(log n) binary search,
/// or `None` before the first line starts or when lyrics are unsynced.
pub fn active_line(lyrics: &Lyrics, position_ms: u32) -> Option<usize> {
    if !lyrics.synced {
        return None;
    }
    let started = lyrics.lines.partition_point(|line| match line.start_ms {
        Some(at) => at <= position_ms,
        None => false,
    });
    started.checked_sub(1)
}

/// Parses Spotify's `color-lyrics` JSON payload (`LINE_SYNCED` or `UNSYNCED`).
///
/// Accepts `startTimeMs` as either a string (`"12340"`) or an integer (`12340`),
/// trims whitespace, filters out empty lines and standalone `♪` (`\u{266a}`) markers,
/// and sorts lines by `start_ms` when `synced == true`.
pub fn parse_spotify_color_lyrics(track_id: &str, json: &JsonValue) -> Option<Lyrics> {
    let lyrics_obj = json.get("lyrics")?;
    let sync_type = lyrics_obj.get("syncType").and_then(|v| v.as_str());
    let is_line_synced = sync_type == Some("LINE_SYNCED");
    let raw_lines = lyrics_obj.get("lines")?.as_array()?;

    let mut lines = Vec::with_capacity(raw_lines.len());
    for item in raw_lines {
        let words = match item.get("words").and_then(|v| v.as_str()) {
            Some(w) => w.trim(),
            None => continue,
        };
        if words.is_empty() || words == "\u{266a}" {
            continue;
        }
        let start_ms = if is_line_synced {
            item.get("startTimeMs").and_then(|v| {
                v.as_str()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .or_else(|| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            })
        } else {
            None
        };
        lines.push(LyricLine {
            start_ms,
            text: words.to_string(),
        });
    }

    if lines.is_empty() {
        return None;
    }

    let synced = is_line_synced && lines.iter().all(|l| l.start_ms.is_some());
    if synced {
        lines.sort_by_key(|l| l.start_ms);
    }
    Some(Lyrics {
        track_id: track_id.to_string(),
        lines,
        synced,
        instrumental: false,
        source: "spotify".to_string(),
    })
}

/// Parses LRC-formatted text (`[mm:ss.xx]`, `[mm:ss.xxx]`, `[mm:ss]`) into sorted `LyricLine`s.
///
/// Handles multiple leading timestamps per line (e.g. `[01:00.1][02:00.123]Chorus`)
/// and skips metadata tags such as `[ar:Artist]`.
pub fn parse_lrc_lines(lrc: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    for raw in lrc.lines() {
        let mut rest = raw.trim_start();
        let mut times = Vec::new();
        while let Some((ms, consumed)) = leading_stamp(rest) {
            times.push(ms);
            rest = &rest[consumed..];
        }
        if times.is_empty() {
            continue;
        }
        let body = rest.trim();
        for start_ms in times {
            lines.push(LyricLine {
                start_ms: Some(start_ms),
                text: body.to_string(),
            });
        }
    }
    lines.sort_by_key(|line| line.start_ms);
    lines
}

/// Parses LRC-formatted text into a synced `Lyrics` struct, returning `None` if no timed lines exist.
pub fn parse_lrc(track_id: &str, lrc: &str, source: &str) -> Option<Lyrics> {
    let lines = parse_lrc_lines(lrc);
    if lines.is_empty() {
        return None;
    }
    Some(Lyrics {
        track_id: track_id.to_string(),
        lines,
        synced: true,
        instrumental: false,
        source: source.to_string(),
    })
}

/// Parses either timed LRC text or plain unsynced lyrics text.
pub fn from_text(track_id: &str, text: &str, source: &str) -> Option<Lyrics> {
    if text.trim().is_empty() {
        return None;
    }
    if let Some(synced) = parse_lrc(track_id, text, source) {
        return Some(synced);
    }
    let lines: Vec<LyricLine> = text
        .trim()
        .lines()
        .map(|line| LyricLine {
            start_ms: None,
            text: line.trim_end().to_string(),
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(Lyrics {
        track_id: track_id.to_string(),
        lines,
        synced: false,
        instrumental: false,
        source: source.to_string(),
    })
}

fn leading_stamp(text: &str) -> Option<(u32, usize)> {
    let inner = text.strip_prefix('[')?;
    let close = inner.find(']')?;
    let stamp = &inner[..close];
    let (minutes_str, seconds_part) = stamp.split_once(':')?;
    let sep = seconds_part.find(&['.', ':'][..]);
    let (seconds_str, fraction) = match sep {
        Some(dot) => (&seconds_part[..dot], Some(&seconds_part[dot + 1..])),
        None => (seconds_part, None),
    };
    let minutes: u32 = minutes_str.parse().ok()?;
    let seconds: u32 = seconds_str.parse().ok()?;
    let fraction_ms = match fraction {
        Some(digits) if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) => {
            let take_len = digits.len().min(3);
            let value: u32 = digits[..take_len].parse().ok()?;
            value * 10u32.pow(3u32.saturating_sub(take_len as u32))
        }
        Some(_) => return None,
        None => 0,
    };
    let total_ms = minutes
        .saturating_mul(60_000)
        .saturating_add(seconds.saturating_mul(1_000))
        .saturating_add(fraction_ms);
    Some((total_ms, close + 2))
}

// ============================================================================
// LRCLIB Fetcher with Disk Cache, Duration Ranking, Retry-After & 20s Deadline
// ============================================================================

struct LrclibFailure {
    error: Error,
    retry_after: Option<Duration>,
}

/// Synchronous lyrics fetcher backed by any `HttpTransport` and a SHA-256 disk cache.
pub struct LyricsFetcher<T: HttpTransport> {
    transport: T,
    api_base: String,
    cache_dir: PathBuf,
    sleep_enabled: bool,
    lookup_timeout: Duration,
}

impl<T: HttpTransport> LyricsFetcher<T> {
    pub fn new(transport: T, cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            transport,
            api_base: LRCLIB_API_BASE.to_string(),
            cache_dir: cache_dir.into(),
            sleep_enabled: true,
            lookup_timeout: LOOKUP_TIMEOUT,
        }
    }

    pub fn with_api_base(mut self, api_base: impl Into<String>) -> Self {
        self.api_base = api_base.into();
        self
    }

    pub fn with_sleep_enabled(mut self, enabled: bool) -> Self {
        self.sleep_enabled = enabled;
        self
    }

    pub fn with_lookup_timeout(mut self, timeout: Duration) -> Self {
        self.lookup_timeout = timeout;
        self
    }

    pub fn cache_path_for(&self, query: &LyricsQuery) -> PathBuf {
        cache::cache_path(&self.cache_dir, query)
    }

    /// Reads previously found lyrics from disk cache even if expired (outage fallback).
    pub fn previously_found(&self, query: &LyricsQuery) -> Option<Lyrics> {
        cache::previously_found(&self.cache_path_for(query))
    }

    /// Fetches lyrics for `query` using the disk cache when fresh, falling back to
    /// LRCLIB exact `/get` -> `/search` ranking, and using `previously_found` on outages.
    pub fn fetch(&self, query: &LyricsQuery) -> Result<Option<Lyrics>> {
        self.fetch_at(query, cache::now_epoch_secs())
    }

    /// Fetches lyrics evaluating cache TTLs against an explicit `now_epoch_secs` timestamp.
    pub fn fetch_at(&self, query: &LyricsQuery, now_epoch_secs: u64) -> Result<Option<Lyrics>> {
        let path = self.cache_path_for(query);
        match cache::read_fresh_cache_at(&path, now_epoch_secs) {
            CacheLookup::Hit(lyrics) => return Ok(Some(lyrics)),
            CacheLookup::NegativeHit => return Ok(None),
            CacheLookup::Miss => {}
        }

        match self.lookup(query) {
            Ok(found) => {
                cache::write_cache_at(&path, &found, now_epoch_secs);
                Ok(found)
            }
            Err(err) => {
                if let Some(stale_lyrics) = cache::previously_found(&path) {
                    // Preserve stale lyrics during outage without renewing the cache timestamp.
                    return Ok(Some(stale_lyrics));
                }
                Err(err)
            }
        }
    }

    /// Queries LRCLIB directly without reading or writing the disk cache, bounded by `lookup_timeout`.
    pub fn lookup(&self, query: &LyricsQuery) -> Result<Option<Lyrics>> {
        let title = clean_title(&query.title);
        let artist = clean_artist(&query.artist);
        if title.is_empty() || artist.is_empty() {
            return Ok(None);
        }

        let deadline = Instant::now() + self.lookup_timeout;
        let duration_secs = (query.duration_ms / 1000).to_string();
        let mut exact_qb = QueryBuilder::new()
            .param("artist_name", artist.as_str())
            .param("track_name", title.as_str());
        if !query.album.trim().is_empty() {
            exact_qb = exact_qb.param("album_name", query.album.trim());
        }
        if query.duration_ms > 0 {
            exact_qb = exact_qb.param("duration", duration_secs.as_str());
        }
        let exact_url = exact_qb.build_url(&format!("{}/get", self.api_base));

        let exact_error = match self.get_json(&exact_url, deadline) {
            Ok(Some(json)) => {
                if let Some(record) = LrclibRecord::from_json(&json) {
                    if let Some(lyrics) = record.into_lyrics(&query.track_id) {
                        return Ok(Some(lyrics));
                    }
                }
                None
            }
            Ok(None) => None,
            Err(failure) => {
                let wait = match search_fallback_wait(&failure) {
                    Some(w) => w,
                    None => return Err(failure.error),
                };
                self.wait_within_deadline(wait, deadline)
                    .map_err(|e| e)?;
                Some(failure.error)
            }
        };

        if Instant::now() >= deadline {
            return Err(Error::Network("lyrics lookup timed out".into()));
        }

        let search_url = QueryBuilder::new()
            .param("artist_name", artist.as_str())
            .param("track_name", title.as_str())
            .build_url(&format!("{}/search", self.api_base));

        let candidates_json = self
            .get_json(&search_url, deadline)
            .map_err(|f| f.error)?;
        let candidates: Vec<LrclibRecord> = match candidates_json.as_ref().and_then(|v| v.as_array())
        {
            Some(arr) => arr.iter().filter_map(LrclibRecord::from_json).collect(),
            None => Vec::new(),
        };

        let found = pick_best_candidate(candidates, query)
            .and_then(|record| record.into_lyrics(&query.track_id));

        match (found, exact_error) {
            (None, Some(err)) => Err(err),
            (found, _) => Ok(found),
        }
    }

    fn wait_within_deadline(&self, wait: Duration, deadline: Instant) -> Result<()> {
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::Network("lyrics lookup timed out".into()));
        }
        let remaining = deadline.saturating_duration_since(now);
        if wait > remaining {
            return Err(Error::Network("lyrics lookup timed out".into()));
        }
        if self.sleep_enabled && wait > Duration::from_secs(0) {
            thread::sleep(wait);
        }
        Ok(())
    }

    fn get_json(
        &self,
        url: &str,
        deadline: Instant,
    ) -> std::result::Result<Option<JsonValue>, LrclibFailure> {
        let mut attempt: u32 = 0;
        let response = loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(LrclibFailure {
                    error: Error::Network("lyrics lookup timed out".into()),
                    retry_after: None,
                });
            }
            let remaining_ms = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(REQUEST_TIMEOUT_MS as u128) as u64;
            let req = HttpRequest::get(url)
                .with_header("Accept", "application/json")
                .with_header("User-Agent", "SpotiRust/0.1 (LG webOS 3.5)")
                .with_timeout_ms(remaining_ms.max(1));

            let resp = self.transport.execute(&req).map_err(|error| LrclibFailure {
                error,
                retry_after: None,
            })?;

            let max_retries = if resp.status == 429 {
                RATE_LIMIT_RETRIES
            } else if is_service_busy(resp.status) {
                SERVICE_RETRIES
            } else {
                0
            };

            let wait = parse_retry_after(&resp);
            if attempt >= max_retries || wait > Duration::from_secs(MAX_RETRY_AFTER_SECS) {
                break resp;
            }
            attempt += 1;
            if let Err(err) = self.wait_within_deadline(wait, deadline) {
                return Err(LrclibFailure {
                    error: err,
                    retry_after: None,
                });
            }
        };

        if response.status == 404 || response.status == 400 {
            return Ok(None);
        }
        if response.status == 429 {
            let wait = parse_retry_after(&response);
            return Err(LrclibFailure {
                error: Error::RateLimited {
                    retry_after_secs: wait.as_secs(),
                },
                retry_after: Some(wait),
            });
        }
        if response.status < 200 || response.status >= 300 {
            let wait = parse_retry_after(&response);
            let has_header = response.header_ci("Retry-After").is_some();
            return Err(LrclibFailure {
                error: Error::HttpStatus {
                    status: response.status,
                    body: response.text().unwrap_or_default(),
                },
                retry_after: if has_header { Some(wait) } else { None },
            });
        }

        let json = response.json().map_err(|error| LrclibFailure {
            error,
            retry_after: None,
        })?;
        Ok(Some(json))
    }
}

fn is_service_busy(status: u16) -> bool {
    status >= 502 && status <= 504
}

fn parse_retry_after(resp: &HttpResponse) -> Duration {
    match resp.header_ci("Retry-After") {
        None => Duration::from_secs(1),
        Some(raw) => match raw.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            // Unparsed HTTP date or non-integer: never shorten.
            Err(_) => Duration::from_secs(u64::MAX),
        },
    }
}

fn search_fallback_wait(failure: &LrclibFailure) -> Option<Duration> {
    match &failure.error {
        Error::HttpStatus { status, .. } if is_service_busy(*status) => {
            let wait = failure.retry_after.unwrap_or(Duration::from_secs(1));
            if wait <= Duration::from_secs(MAX_RETRY_AFTER_SECS) {
                Some(wait)
            } else {
                None
            }
        }
        Error::Network(msg) if !msg.contains("timed out") => Some(Duration::from_secs(1)),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
struct LrclibRecord {
    track_name: String,
    artist_name: String,
    duration: Option<f64>,
    instrumental: bool,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

impl LrclibRecord {
    fn from_json(v: &JsonValue) -> Option<Self> {
        if v.as_object().is_none() {
            return None;
        }
        Some(Self {
            track_name: v
                .get("trackName")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            artist_name: v
                .get("artistName")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            duration: v.get("duration").and_then(|x| x.as_f64()),
            instrumental: v
                .get("instrumental")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            synced_lyrics: v
                .get("syncedLyrics")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            plain_lyrics: v
                .get("plainLyrics")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
        })
    }

    fn synced(&self) -> Option<&str> {
        self.synced_lyrics
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    }

    fn plain(&self) -> Option<&str> {
        self.plain_lyrics.as_deref().filter(|s| !s.trim().is_empty())
    }

    fn into_lyrics(self, track_id: &str) -> Option<Lyrics> {
        if self.instrumental {
            return Some(Lyrics {
                track_id: track_id.to_string(),
                lines: Vec::new(),
                synced: false,
                instrumental: true,
                source: "lrclib".to_string(),
            });
        }
        if let Some(synced) = self.synced() {
            if let Some(lyrics) = parse_lrc(track_id, synced, "lrclib") {
                return Some(lyrics);
            }
        }
        let plain = self.plain()?;
        let lines: Vec<LyricLine> = plain
            .lines()
            .map(|line| LyricLine {
                start_ms: None,
                text: line.trim_end().to_string(),
            })
            .collect();
        if lines.is_empty() {
            return None;
        }
        Some(Lyrics {
            track_id: track_id.to_string(),
            lines,
            synced: false,
            instrumental: false,
            source: "lrclib".to_string(),
        })
    }
}

fn score_candidate(record: &LrclibRecord, query: &LyricsQuery) -> Option<i64> {
    if !loose_match(&record.track_name, &clean_title(&query.title)) {
        return None;
    }
    let mut score: i64 = 0;
    if loose_match(&record.artist_name, &clean_artist(&query.artist)) {
        score += 1000;
    }
    if query.duration_ms > 0 {
        if let Some(duration) = record.duration.filter(|d| *d > 0.0) {
            let drift = (duration - (query.duration_ms as f64) / 1000.0).abs();
            if drift > MAX_DRIFT_SECS {
                return None;
            }
            score += ((MAX_DRIFT_SECS - drift) * 10.0) as i64;
        }
    }
    if record.synced().is_some() {
        score += 200;
    } else if record.plain().is_some() {
        score += 50;
    }
    Some(score)
}

fn pick_best_candidate(records: Vec<LrclibRecord>, query: &LyricsQuery) -> Option<LrclibRecord> {
    let mut best: Option<(i64, LrclibRecord)> = None;
    for record in records {
        let candidate_score = match score_candidate(&record, query) {
            Some(s) => s,
            None => continue,
        };
        let is_better = match &best {
            None => true,
            Some((held, _)) => candidate_score > *held,
        };
        if is_better {
            best = Some((candidate_score, record));
        }
    }
    best.map(|(_, record)| record)
}

// ============================================================================
// Title & Artist Cleaning + Loose Normalization (ported from Spotifast)
// ============================================================================

const BRACKET_NOISE: &[&str] = &[
    "remaster",
    "remastered",
    "remix",
    "live",
    "acoustic",
    "version",
    "edit",
    "mix",
    "mono",
    "stereo",
    "deluxe",
    "bonus",
    "expanded",
    "explicit",
    "anniversary",
    "feat",
    "featuring",
    "with",
];

const SUFFIX_NOISE: &[&str] = &[
    "remaster",
    "remastered",
    "radio edit",
    "single version",
    "album version",
    "live",
    "mono",
    "stereo",
    "rerecorded",
    "re-recorded",
];

fn is_disposable(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

fn has_phrase(text: &str, phrase: &str) -> bool {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|word| !word.is_empty())
        .map(|word| word.trim_matches('-').to_string())
        .collect();
    let wanted: Vec<&str> = phrase.split(' ').collect();
    if wanted.is_empty() || words.len() < wanted.len() {
        return false;
    }
    words
        .windows(wanted.len())
        .any(|window| window.iter().zip(&wanted).all(|(a, b)| a == b))
}

/// Strips remaster/live/featuring suffixes that Spotify includes and LRCLIB omits.
pub fn clean_title(title: &str) -> String {
    let original: String = title.chars().filter(|c| !is_disposable(*c)).collect();
    let mut cleaned = String::with_capacity(original.len());
    let mut rest = original.as_str();
    while let Some(open) = rest.find(&['(', '['][..]) {
        let closer = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let close = match rest[open..].find(closer) {
            Some(c) => c,
            None => break,
        };
        let inner = &rest[open + 1..open + close];
        let noisy = BRACKET_NOISE.iter().any(|word| has_phrase(inner, word));
        if noisy {
            cleaned.push_str(rest[..open].trim_end());
        } else {
            cleaned.push_str(&rest[..open + close + 1]);
        }
        rest = &rest[open + close + 1..];
    }
    cleaned.push_str(rest);
    let mut cleaned = cleaned.trim().to_string();

    let mut cut = None;
    for (index, _) in cleaned.match_indices(" - ") {
        let tail = &cleaned[index + 3..];
        let first_word_is_year = match tail.split_whitespace().next() {
            Some(word) => word.len() == 4 && word.chars().all(|c| c.is_ascii_digit()),
            None => false,
        };
        if SUFFIX_NOISE.iter().any(|phrase| has_phrase(tail, phrase))
            || (first_word_is_year && has_phrase(tail, "version"))
        {
            cut = Some(index);
            break;
        }
    }
    if let Some(index) = cut {
        cleaned.truncate(index);
    }

    let cleaned = strip_featuring(cleaned.trim());
    if cleaned.is_empty() {
        original.trim().to_string()
    } else {
        cleaned
    }
}

fn strip_featuring(text: &str) -> String {
    let mut lower = String::with_capacity(text.len());
    let mut starts: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (at, character) in text.char_indices() {
        for lowered in character.to_lowercase() {
            for _ in 0..lowered.len_utf8() {
                starts.push(at);
            }
            lower.push(lowered);
        }
    }
    starts.push(text.len());

    let mut cut: Option<usize> = None;
    for marker in &["featuring", "feat", "ft"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(marker) {
            let start = from + found;
            let end = start + marker.len();
            let before = lower[..start]
                .trim_end_matches(&['-', '('][..])
                .trim_end();
            let preceded = before.len() < start && !before.is_empty();
            let followed = lower[end..]
                .strip_prefix('.')
                .unwrap_or(&lower[end..])
                .starts_with(' ');
            if preceded && followed {
                let at = before.len();
                cut = Some(match cut {
                    Some(held) => held.min(at),
                    None => at,
                });
                break;
            }
            from = end;
        }
    }

    match cut {
        Some(at) => text[..starts[at]].trim().to_string(),
        None => text.trim().to_string(),
    }
}

/// Cleans collaboration markers and semicolon-separated duplicate artist names.
pub fn clean_artist(artist: &str) -> String {
    let original: String = artist.chars().filter(|c| !is_disposable(*c)).collect();
    let cleaned = strip_featuring(&original);
    let cleaned = cleaned.split(';').next().unwrap_or("").trim();
    if cleaned.is_empty() {
        original.trim().to_string()
    } else {
        cleaned.to_string()
    }
}

fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        let folded = fold_latin(c);
        if folded == '\'' || folded == '\u{2019}' || folded == '`' {
            continue;
        }
        if folded == '&' {
            for ch in &[' ', 'a', 'n', 'd', ' '] {
                push_normalized(&mut out, &mut space, *ch);
            }
            continue;
        }
        push_normalized(&mut out, &mut space, folded);
    }
    out.trim().to_string()
}

fn push_normalized(out: &mut String, space: &mut bool, c: char) {
    if c.is_alphanumeric() {
        out.extend(c.to_lowercase());
        *space = false;
    } else if !*space {
        out.push(' ');
        *space = true;
    }
}

fn fold_latin(c: char) -> char {
    match c {
        'À'..='Å' | 'à'..='å' => 'a',
        'Ç' | 'ç' => 'c',
        'È'..='Ë' | 'è'..='ë' => 'e',
        'Ì'..='Ï' | 'ì'..='ï' => 'i',
        'Ñ' | 'ñ' => 'n',
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => 'o',
        'Ù'..='Ü' | 'ù'..='ü' => 'u',
        'Ý' | 'ý' | 'ÿ' => 'y',
        'ß' => 's',
        _ => c,
    }
}

pub fn loose_match(left: &str, right: &str) -> bool {
    let a = normalize(left);
    let b = normalize(right);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.contains(&b) || b.contains(&a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct MockTransport {
        responses: Mutex<VecDeque<Result<HttpResponse>>>,
        urls: Mutex<Vec<String>>,
    }

    impl MockTransport {
        fn new(responses: Vec<Result<HttpResponse>>) -> Self {
            Self {
                responses: Mutex::new(responses.into_iter().collect()),
                urls: Mutex::new(Vec::new()),
            }
        }

        fn recorded_urls(&self) -> Vec<String> {
            self.urls.lock().unwrap().clone()
        }
    }

    impl HttpTransport for MockTransport {
        fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
            self.urls.lock().unwrap().push(req.url.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(Error::Network("no more mock responses".into())))
        }
    }

    fn ok_json(body: &str) -> Result<HttpResponse> {
        Ok(HttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.as_bytes().to_vec(),
        })
    }

    fn status_resp(status: u16, retry_after: Option<&str>) -> Result<HttpResponse> {
        let mut headers = Vec::new();
        if let Some(ra) = retry_after {
            headers.push(("Retry-After".into(), ra.into()));
        }
        Ok(HttpResponse {
            status,
            headers,
            body: Vec::new(),
        })
    }

    fn sample_query() -> LyricsQuery {
        LyricsQuery {
            track_id: "trk_1".into(),
            artist: "Daft Punk".into(),
            title: "Get Lucky (Remastered 2023)".into(),
            album: "Random Access Memories".into(),
            duration_ms: 248_000,
        }
    }

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "spotirust_lyrics_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn test_parse_spotify_color_lyrics_sorted_and_unsynced() {
        let synced_json = JsonValue::parse(
            r#"{
                "lyrics": {
                    "syncType": "LINE_SYNCED",
                    "lines": [
                        {"startTimeMs": 5000, "words": "Second line"},
                        {"startTimeMs": "2000", "words": "♪"},
                        {"startTimeMs": "2500", "words": "   "},
                        {"startTimeMs": "1000", "words": "  First line  "}
                    ]
                }
            }"#,
        )
        .unwrap();

        let parsed = parse_spotify_color_lyrics("t1", &synced_json).unwrap();
        assert_eq!(parsed.track_id, "t1");
        assert!(parsed.synced);
        assert_eq!(parsed.source, "spotify");
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start_ms, Some(1000));
        assert_eq!(parsed.lines[0].text, "First line");
        assert_eq!(parsed.lines[1].start_ms, Some(5000));
        assert_eq!(parsed.lines[1].text, "Second line");

        let unsynced_json = JsonValue::parse(
            r#"{
                "lyrics": {
                    "syncType": "UNSYNCED",
                    "lines": [
                        {"startTimeMs": "0", "words": "Plain line one"},
                        {"startTimeMs": "0", "words": "♪"}
                    ]
                }
            }"#,
        )
        .unwrap();
        let unsynced = parse_spotify_color_lyrics("t2", &unsynced_json).unwrap();
        assert!(!unsynced.synced);
        assert_eq!(unsynced.lines.len(), 1);
        assert_eq!(unsynced.lines[0].start_ms, None);
    }

    #[test]
    fn test_parse_lrc_multi_timestamps_sorting_and_active_line() {
        let lrc = "[ar:Artist]\n[00:12.50]First\n[00:05]Early\n[01:00.1][02:00.123]Twice\n\nNo stamp\n";
        let lyrics = parse_lrc("t3", lrc, "lrclib").unwrap();
        assert!(lyrics.synced);
        let times: Vec<u32> = lyrics.lines.iter().filter_map(|l| l.start_ms).collect();
        assert_eq!(times, vec![5_000, 12_500, 60_100, 120_123]);
        assert_eq!(lyrics.lines[0].text, "Early");
        assert_eq!(lyrics.lines[2].text, "Twice");
        assert_eq!(lyrics.lines[3].text, "Twice");

        assert_eq!(active_line(&lyrics, 0), None);
        assert_eq!(active_line(&lyrics, 4_999), None);
        assert_eq!(active_line(&lyrics, 5_000), Some(0));
        assert_eq!(active_line(&lyrics, 12_499), Some(0));
        assert_eq!(active_line(&lyrics, 12_500), Some(1));
        assert_eq!(active_line(&lyrics, 999_999), Some(3));

        let plain = Lyrics {
            synced: false,
            lines: lyrics.lines.clone(),
            ..Lyrics::default()
        };
        assert_eq!(active_line(&plain, 15_000), None);
    }

    #[test]
    fn test_lrclib_exact_then_structured_search_artist_and_track_name() {
        let cache_dir = temp_cache_dir("ranking");
        let transport = MockTransport::new(vec![
            status_resp(404, None),
            ok_json(
                r#"[
                    {"trackName":"Get Lucky","artistName":"Daft Punk","duration":308.0,"syncedLyrics":"[00:01.00] Too far"},
                    {"trackName":"Get Lucky","artistName":"Daft Punk","duration":247.0,"plainLyrics":"Plain closer"},
                    {"trackName":"Get Lucky","artistName":"Daft Punk","duration":250.0,"syncedLyrics":"[00:02.00] Synced winner"},
                    {"trackName":"Other Song","artistName":"Daft Punk","duration":248.0,"syncedLyrics":"[00:01.00] Wrong"}
                ]"#,
            ),
        ]);

        let fetcher = LyricsFetcher::new(transport, &cache_dir).with_sleep_enabled(false);
        let found = fetcher.fetch(&sample_query()).unwrap().unwrap();
        assert!(found.synced);
        assert_eq!(found.lines[0].text, "Synced winner");
        assert_eq!(found.track_id, "trk_1");

        let urls = fetcher.transport.recorded_urls();
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/get?"));
        assert!(urls[1].contains("/search?artist_name=Daft%20Punk&track_name=Get%20Lucky"));
        assert!(!urls[1].contains("?q="));

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn test_lrclib_retry_after_cap_and_no_shortening_on_503_fallback() {
        let cache_dir = temp_cache_dir("retry");
        let transport = MockTransport::new(vec![
            status_resp(429, Some("2")),
            status_resp(429, Some("2")),
            ok_json(r#"{"syncedLyrics":"[00:03.00] Retried OK"}"#),
        ]);
        let fetcher = LyricsFetcher::new(transport, &cache_dir).with_sleep_enabled(false);
        let found = fetcher.fetch(&sample_query()).unwrap().unwrap();
        assert_eq!(found.lines[0].text, "Retried OK");
        assert_eq!(fetcher.transport.recorded_urls().len(), 3);

        // Long Retry-After on 503 must NOT be shortened or bypassed by /search
        let transport_long_503 = MockTransport::new(vec![status_resp(503, Some("60"))]);
        let fetcher_long_503 =
            LyricsFetcher::new(transport_long_503, &cache_dir).with_sleep_enabled(false);
        let err = fetcher_long_503.lookup(&sample_query()).unwrap_err();
        assert_eq!(
            err,
            Error::HttpStatus {
                status: 503,
                body: String::new()
            }
        );
        assert_eq!(fetcher_long_503.transport.recorded_urls().len(), 1);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn test_lookup_overall_timeout_deadline_stops_chained_retries() {
        let cache_dir = temp_cache_dir("deadline");
        let transport = MockTransport::new(vec![
            status_resp(429, Some("2")),
            status_resp(429, Some("2")),
            status_resp(429, Some("2")),
            ok_json(r#"{"syncedLyrics":"[00:01.00] Too late"}"#),
        ]);
        // Set a 1s overall lookup deadline; a 2s Retry-After exceeds remaining budget immediately.
        let fetcher = LyricsFetcher::new(transport, &cache_dir)
            .with_sleep_enabled(false)
            .with_lookup_timeout(Duration::from_secs(1));
        let err = fetcher.lookup(&sample_query()).unwrap_err();
        assert_eq!(err, Error::Network("lyrics lookup timed out".into()));
        assert_eq!(fetcher.transport.recorded_urls().len(), 1);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn test_disk_cache_ttl_corrupted_miss_clock_skew_outage_and_200_file_pruning() {
        let cache_dir = temp_cache_dir("cache_hygiene");
        let q = sample_query();
        let t0: u64 = 1_700_000_000;

        // 1. Positive cache + 30-day TTL + outage fallback
        let transport = MockTransport::new(vec![ok_json(
            r#"{"syncedLyrics":"[00:01.00] Cached line"}"#,
        )]);
        let fetcher = LyricsFetcher::new(transport, &cache_dir).with_sleep_enabled(false);
        let res = fetcher.fetch_at(&q, t0).unwrap().unwrap();
        assert_eq!(res.lines[0].text, "Cached line");

        // Clock skew (now < cached_at) -> Miss (not Hit)
        assert_eq!(
            cache::read_fresh_cache_at(&fetcher.cache_path_for(&q), t0 - 100),
            CacheLookup::Miss
        );

        // Within 30 days -> Hit
        assert!(matches!(
            cache::read_fresh_cache_at(
                &fetcher.cache_path_for(&q),
                t0 + cache::CACHE_TTL_SECS - 10
            ),
            CacheLookup::Hit(_)
        ));

        // After 30 days during outage -> falls back to previously_found
        let outage_transport = MockTransport::new(vec![
            status_resp(503, Some("1")),
            status_resp(503, Some("1")),
            status_resp(503, Some("1")),
            status_resp(503, Some("1")),
        ]);
        let outage_fetcher =
            LyricsFetcher::new(outage_transport, &cache_dir).with_sleep_enabled(false);
        let fallback = outage_fetcher
            .fetch_at(&q, t0 + cache::CACHE_TTL_SECS + 60)
            .unwrap()
            .unwrap();
        assert_eq!(fallback.lines[0].text, "Cached line");

        // 2. Corrupted non-null "found" JSON MUST return CacheLookup::Miss (never NegativeHit)
        let corrupt_path = cache_dir.join("corrupt.json");
        std::fs::write(
            &corrupt_path,
            format!(r#"{{"cached_at_epoch_secs":{},"found":"corrupted"}}"#, t0),
        )
        .unwrap();
        assert_eq!(
            cache::read_fresh_cache_at(&corrupt_path, t0 + 10),
            CacheLookup::Miss
        );

        // 3. Negative cache expires after 7 days and never triggers outage fallback
        let neg_q = LyricsQuery {
            track_id: "trk_none".into(),
            artist: "Unknown".into(),
            title: "Missing Song".into(),
            album: String::new(),
            duration_ms: 120_000,
        };
        let neg_transport = MockTransport::new(vec![
            status_resp(404, None),
            ok_json("[]"),
            status_resp(503, Some("1")),
            status_resp(503, Some("1")),
            status_resp(503, Some("1")),
            status_resp(503, Some("1")),
        ]);
        let neg_fetcher = LyricsFetcher::new(neg_transport, &cache_dir).with_sleep_enabled(false);
        assert!(neg_fetcher.fetch_at(&neg_q, t0).unwrap().is_none());
        assert_eq!(
            cache::read_fresh_cache_at(
                &neg_fetcher.cache_path_for(&neg_q),
                t0 + cache::NEGATIVE_CACHE_TTL_SECS - 10
            ),
            CacheLookup::NegativeHit
        );
        assert!(neg_fetcher
            .fetch_at(&neg_q, t0 + cache::NEGATIVE_CACHE_TTL_SECS + 60)
            .is_err());

        // 4. 200-file disk cache cap pruning
        let prune_dir = temp_cache_dir("prune_200");
        for i in 0..215 {
            let p = prune_dir.join(format!("entry_{:03}.json", i));
            cache::write_cache_at(&p, &None, t0 + i as u64);
        }
        let count = std::fs::read_dir(&prune_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x == "json")
                    .unwrap_or(false)
            })
            .count();
        assert!(count <= cache::MAX_CACHE_FILES);

        let _ = std::fs::remove_dir_all(&cache_dir);
        let _ = std::fs::remove_dir_all(&prune_dir);
    }

    #[test]
    fn test_clean_title_artist_and_unicode_featuring() {
        assert_eq!(clean_title("Song (Remastered 2011)"), "Song");
        assert_eq!(clean_title("Song - Live at Wembley"), "Song");
        assert_eq!(clean_title("Song - 2009 Remaster"), "Song");
        assert_eq!(clean_title("Song (Part One)"), "Song (Part One)");
        assert_eq!(clean_title("\u{130}\u{130} feat. Someone"), "\u{130}\u{130}");
        assert_eq!(
            clean_title("\u{1e9e} caf\u{e9} feat. Someone"),
            "\u{1e9e} caf\u{e9}"
        );
        assert_eq!(clean_artist("TOOL;Tool"), "TOOL");
        assert!(loose_match("Beyoncé", "beyonce"));
        assert!(loose_match("Rock & Roll", "rock and roll"));
    }
}
