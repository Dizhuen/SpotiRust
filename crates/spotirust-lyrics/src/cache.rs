//! SHA-256 disk cache and bounded in-memory hot cache for lyrics.
//!
//! Disk cache features:
//! - Separate positive (30-day) and negative (7-day) TTLs
//! - Stale outage fallback (`previously_found`)
//! - 512 KB read cap and 200-file LRU/mtime pruning
//! - Explicit per-entry invalidation (`invalidate_entry`) and full purge (`clear_cache_dir`)
//!
//! In-memory cache (`LyricsMemoryCache`) keeps at most two tracks (active + preloaded next track)
//! for instant gapless lyrics transitions and deterministic invalidation on track changes.

use crate::LyricsQuery;
use spotirust_core::crypto::sha256_hex;
use spotirust_core::json::JsonValue;
use spotirust_core::models::{LyricLine, Lyrics};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Found lyrics are cached for 30 days.
pub const CACHE_TTL_SECS: u64 = 30 * 24 * 60 * 60;

/// Negative ("no lyrics") cache entries expire after 7 days.
pub const NEGATIVE_CACHE_TTL_SECS: u64 = 7 * 24 * 60 * 60;

/// Maximum number of cached `.json` files kept on disk (LG webOS Flash budget).
pub const MAX_CACHE_FILES: usize = 200;

/// Maximum cache file size (512 KB) read into memory.
pub const MAX_CACHE_FILE_BYTES: u64 = 512 * 1024;

/// Result of inspecting the disk cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLookup {
    /// Fresh lyrics hit.
    Hit(Lyrics),
    /// Fresh negative hit ("no lyrics found").
    NegativeHit,
    /// Missing, expired, clock-skewed, oversized, or corrupted entry.
    Miss,
}

/// Bounded 2-slot in-memory lyrics cache (active track + preloaded next track).
///
/// Designed for LG webOS RAM budgets and gapless track transitions:
/// - `preload(next_track_id, lyrics)` stages the upcoming track's lyrics ahead of time.
/// - `on_track_changed(new_track_id)` atomically promotes a preloaded hit into the active slot
///   or invalidates the stale active track so outdated lyrics are never displayed.
#[derive(Debug, Clone, Default)]
pub struct LyricsMemoryCache {
    active: Option<(String, Option<Lyrics>)>,
    preloaded: Option<(String, Option<Lyrics>)>,
}

impl LyricsMemoryCache {
    pub fn new() -> Self {
        Self {
            active: None,
            preloaded: None,
        }
    }

    /// Sets the active track's lyrics (or `None` to record a negative lookup).
    pub fn set_active(&mut self, track_id: impl Into<String>, lyrics: Option<Lyrics>) {
        let id = track_id.into();
        if self.preloaded.as_ref().map(|(k, _)| k.as_str()) == Some(id.as_str()) {
            self.preloaded = None;
        }
        self.active = Some((id, lyrics));
    }

    /// Preloads lyrics (or a negative result) for an upcoming track without disturbing the active track.
    pub fn preload(&mut self, track_id: impl Into<String>, lyrics: Option<Lyrics>) {
        let id = track_id.into();
        if self.active.as_ref().map(|(k, _)| k.as_str()) == Some(id.as_str()) {
            self.active = Some((id, lyrics));
            return;
        }
        self.preloaded = Some((id, lyrics));
    }

    /// Returns the track ID currently held in the active slot, if any.
    pub fn active_track_id(&self) -> Option<&str> {
        self.active.as_ref().map(|(id, _)| id.as_str())
    }

    /// Returns the currently active lyrics, if present and positive.
    pub fn active_lyrics(&self) -> Option<&Lyrics> {
        self.active.as_ref().and_then(|(_, l)| l.as_ref())
    }

    /// Returns the track ID currently staged in the preloaded slot, if any.
    pub fn preloaded_track_id(&self) -> Option<&str> {
        self.preloaded.as_ref().map(|(id, _)| id.as_str())
    }

    /// Returns the preloaded lyrics, if present and positive.
    pub fn preloaded_lyrics(&self) -> Option<&Lyrics> {
        self.preloaded.as_ref().and_then(|(_, l)| l.as_ref())
    }

    /// Returns `true` if `track_id` is staged in the preloaded slot.
    pub fn has_preloaded(&self, track_id: &str) -> bool {
        self.preloaded_track_id() == Some(track_id)
    }

    /// Returns `true` if `track_id` is cached in either the `active` or `preloaded` slot.
    pub fn contains_track(&self, track_id: &str) -> bool {
        self.active_track_id() == Some(track_id) || self.preloaded_track_id() == Some(track_id)
    }

    /// Alias for [`contains_track`]: returns `true` if `track_id` is in `active` or `preloaded`.
    pub fn has_cached(&self, track_id: &str) -> bool {
        self.contains_track(track_id)
    }

    /// Looks up `track_id` across both `active` and `preloaded` slots without disk/network I/O.
    ///
    /// Returns `Some(&Some(lyrics))` on positive hit, `Some(&None)` on cached negative hit,
    /// or `None` if `track_id` is not present in memory.
    pub fn get(&self, track_id: &str) -> Option<&Option<Lyrics>> {
        if let Some((ref id, ref lyrics)) = self.active {
            if id == track_id {
                return Some(lyrics);
            }
        }
        if let Some((ref id, ref lyrics)) = self.preloaded {
            if id == track_id {
                return Some(lyrics);
            }
        }
        None
    }

    /// Handles a track change to `new_track_id`.
    ///
    /// - If `new_track_id` is already active, returns `Some(active_lyrics.clone())`.
    /// - If `new_track_id` was preloaded, promotes it into `active` and returns `Some(promoted.clone())`.
    /// - Otherwise invalidates the stale `active` slot and returns `None` so the caller fetches fresh lyrics.
    pub fn on_track_changed(&mut self, new_track_id: &str) -> Option<Option<Lyrics>> {
        if let Some((ref id, ref lyrics)) = self.active {
            if id == new_track_id {
                return Some(lyrics.clone());
            }
        }
        if let Some((id, lyrics)) = self.preloaded.take() {
            if id == new_track_id {
                let result = lyrics.clone();
                self.active = Some((id, lyrics));
                return Some(result);
            }
        }
        self.active = None;
        None
    }

    /// Explicitly invalidates `track_id` from active and/or preloaded slots.
    pub fn invalidate(&mut self, track_id: &str) {
        if self.active_track_id() == Some(track_id) {
            self.active = None;
        }
        if self.preloaded_track_id() == Some(track_id) {
            self.preloaded = None;
        }
    }

    /// Clears both active and preloaded slots.
    pub fn clear(&mut self) {
        self.active = None;
        self.preloaded = None;
    }
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Computes the SHA-256 hex cache key for a `LyricsQuery`.
pub fn cache_key(query: &LyricsQuery) -> String {
    let raw = format!(
        "{}|{}|{}|{}",
        query.artist, query.title, query.album, query.duration_ms
    );
    sha256_hex(raw.as_bytes())
}

pub fn cache_path(cache_dir: &Path, query: &LyricsQuery) -> PathBuf {
    cache_dir.join(format!("{}.json", cache_key(query)))
}

/// Removes a single disk cache entry for `query`, returning `true` if a file was deleted.
pub fn invalidate_entry(cache_dir: &Path, query: &LyricsQuery) -> bool {
    let path = cache_path(cache_dir, query);
    fs::remove_file(path).is_ok()
}

/// Removes all `.json` and `.tmp` cache files in `cache_dir`, returning the number of deleted files.
pub fn clear_cache_dir(cache_dir: &Path) -> usize {
    let entries = match fs::read_dir(cache_dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let p = entry.path();
        let is_cache_file = p
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("tmp"))
            .unwrap_or(false);
        if is_cache_file && fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

struct CacheEntry {
    cached_at_epoch_secs: u64,
    found: Option<Lyrics>,
}

fn lyrics_to_json(lyrics: &Lyrics) -> JsonValue {
    let lines = lyrics
        .lines
        .iter()
        .map(|line| {
            JsonValue::object(vec![
                (
                    "start_ms",
                    match line.start_ms {
                        Some(ms) => JsonValue::Number(ms as f64),
                        None => JsonValue::Null,
                    },
                ),
                ("text", JsonValue::String(line.text.clone())),
            ])
        })
        .collect();
    JsonValue::object(vec![
        ("track_id", JsonValue::String(lyrics.track_id.clone())),
        ("lines", JsonValue::Array(lines)),
        ("synced", JsonValue::Bool(lyrics.synced)),
        ("instrumental", JsonValue::Bool(lyrics.instrumental)),
        ("source", JsonValue::String(lyrics.source.clone())),
    ])
}

fn lyrics_from_json(v: &JsonValue) -> Option<Lyrics> {
    if v.as_object().is_none() {
        return None;
    }
    let track_id = v.get("track_id").and_then(|x| x.as_str())?.to_string();
    let synced = v.get("synced").and_then(|x| x.as_bool())?;
    let instrumental = v
        .get("instrumental")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let source = v
        .get("source")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let raw_lines = v.get("lines").and_then(|x| x.as_array())?;
    let mut lines = Vec::with_capacity(raw_lines.len());
    for item in raw_lines {
        let text = item.get("text").and_then(|x| x.as_str())?.to_string();
        let start_ms = item
            .get("start_ms")
            .and_then(|x| x.as_u64())
            .map(|n| n as u32);
        lines.push(LyricLine { start_ms, text });
    }
    Some(Lyrics {
        track_id,
        lines,
        synced,
        instrumental,
        source,
    })
}

fn read_entry(path: &Path) -> Option<CacheEntry> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_CACHE_FILE_BYTES {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let val = JsonValue::parse(&text).ok()?;
    let cached_at_epoch_secs = val
        .get("cached_at_epoch_secs")
        .and_then(|x| x.as_u64())?;
    let found = match val.get("found")? {
        JsonValue::Null => None,
        other => match lyrics_from_json(other) {
            Some(lyrics) => Some(lyrics),
            // Corrupted non-null "found" payload MUST NOT become a 7-day NegativeHit.
            None => return None,
        },
    };
    Some(CacheEntry {
        cached_at_epoch_secs,
        found,
    })
}

/// Reads a cache entry if it is still within its TTL at `now_secs`.
///
/// - Handles clock skew (`now_secs < cached_at_epoch_secs`) by returning `CacheLookup::Miss`.
/// - Corrupted non-null `"found"` payloads return `CacheLookup::Miss`.
pub fn read_fresh_cache_at(path: &Path, now_secs: u64) -> CacheLookup {
    let entry = match read_entry(path) {
        Some(e) => e,
        None => return CacheLookup::Miss,
    };
    if now_secs < entry.cached_at_epoch_secs {
        return CacheLookup::Miss;
    }
    let age = now_secs - entry.cached_at_epoch_secs;
    let ttl = if entry.found.is_some() {
        CACHE_TTL_SECS
    } else {
        NEGATIVE_CACHE_TTL_SECS
    };
    if age >= ttl {
        return CacheLookup::Miss;
    }
    match entry.found {
        Some(lyrics) => CacheLookup::Hit(lyrics),
        None => CacheLookup::NegativeHit,
    }
}

/// Reads a fresh cache entry using current wall-clock time.
pub fn read_fresh_cache(path: &Path) -> CacheLookup {
    read_fresh_cache_at(path, now_epoch_secs())
}

/// Outage fallback: returns previously found lyrics even if their 30-day TTL has expired.
///
/// An expired negative answer (`None`) is NEVER returned here so transient outages
/// never turn a failed lookup into "no lyrics".
pub fn previously_found(path: &Path) -> Option<Lyrics> {
    read_entry(path).and_then(|entry| entry.found)
}

/// Atomically writes a cache entry (`Some(lyrics)` or negative `None`) with the given timestamp,
/// unlinking `.tmp` on failure and pruning oldest cache files if `MAX_CACHE_FILES` is exceeded.
pub fn write_cache_at(path: &Path, found: &Option<Lyrics>, now_secs: u64) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let payload = JsonValue::object(vec![
        (
            "cached_at_epoch_secs",
            JsonValue::Number(now_secs as f64),
        ),
        (
            "found",
            match found {
                Some(lyrics) => lyrics_to_json(lyrics),
                None => JsonValue::Null,
            },
        ),
    ])
    .to_json_string();

    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return;
    }

    if let Some(parent) = path.parent() {
        prune_cache_dir(parent, path, MAX_CACHE_FILES);
    }
}

/// Atomically writes a cache entry using the current wall-clock timestamp.
pub fn write_cache(path: &Path, found: &Option<Lyrics>) {
    write_cache_at(path, found, now_epoch_secs());
}

fn prune_cache_dir(dir: &Path, keep_path: &Path, max_files: usize) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let is_json = p
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("json"))
            .unwrap_or(false);
        if !is_json || p == keep_path {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        files.push((modified, p));
    }

    let total = files.len() + if keep_path.exists() { 1 } else { 0 };
    if total <= max_files {
        return;
    }

    files.sort_by_key(|(mtime, _)| *mtime);
    let to_remove = total - max_files;
    for (_, p) in files.into_iter().take(to_remove) {
        let _ = fs::remove_file(p);
    }
}
