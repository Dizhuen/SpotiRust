//! SHA-256 disk cache and bounded in-memory hot cache for lyrics.
//!
//! Disk cache features:
//! - Separate positive (30-day) and negative (7-day) TTLs
//! - Stale outage fallback (`previously_found`)
//! - 512 KB read cap and 200-file LRU/mtime pruning (two-phase, zero `stat()` when under cap)
//! - Direct streaming JSON serialization (zero intermediate `JsonValue` AST allocations)
//! - Race-free atomic temp file naming (`<pid>-<seq>.tmp`, adapted from spotifast)
//! - Explicit per-entry invalidation (`invalidate_entry`) and full purge (`clear_cache_dir`)
//!
//! In-memory cache (`LyricsMemoryCache`) keeps at most two tracks (active + preloaded next track)
//! for instant gapless lyrics transitions and deterministic invalidation on track changes.

use crate::LyricsQuery;
use spotirust_core::crypto::sha256_hex;
use spotirust_core::json::{write_escaped_into, JsonValue};
use spotirust_core::models::{LyricLine, Lyrics};
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
    let cap = query.artist.len() + query.title.len() + query.album.len() + 24;
    let mut raw = String::with_capacity(cap);
    raw.push_str(&query.artist);
    raw.push('|');
    raw.push_str(&query.title);
    raw.push('|');
    raw.push_str(&query.album);
    raw.push('|');
    let _ = write!(raw, "{}", query.duration_ms);
    sha256_hex(raw.as_bytes())
}

pub fn cache_path(cache_dir: &Path, query: &LyricsQuery) -> PathBuf {
    let mut file_name = cache_key(query);
    file_name.push_str(".json");
    cache_dir.join(file_name)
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

/// Streams a cache entry directly into a single pre-sized JSON `String`,
/// avoiding intermediate `JsonValue` AST allocations and per-line clones.
fn serialize_cache_entry(found: &Option<Lyrics>, now_secs: u64) -> String {
    let est_cap = match found {
        Some(lyrics) => {
            let text_bytes: usize = lyrics.lines.iter().map(|l| l.text.len() + 36).sum();
            128 + lyrics.track_id.len() + lyrics.source.len() + text_bytes
        }
        None => 64,
    };
    let mut out = String::with_capacity(est_cap);
    let _ = write!(out, "{{\"cached_at_epoch_secs\":{},\"found\":", now_secs);
    match found {
        None => out.push_str("null"),
        Some(lyrics) => {
            out.push_str("{\"track_id\":\"");
            write_escaped_into(&lyrics.track_id, &mut out);
            out.push_str("\",\"lines\":[");
            for (i, line) in lyrics.lines.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str("{\"start_ms\":");
                match line.start_ms {
                    Some(ms) => {
                        let _ = write!(out, "{}", ms);
                    }
                    None => out.push_str("null"),
                }
                out.push_str(",\"text\":\"");
                write_escaped_into(&line.text, &mut out);
                out.push_str("\"}");
            }
            out.push_str("],\"synced\":");
            out.push_str(if lyrics.synced { "true" } else { "false" });
            out.push_str(",\"instrumental\":");
            out.push_str(if lyrics.instrumental { "true" } else { "false" });
            out.push_str(",\"source\":\"");
            write_escaped_into(&lyrics.source, &mut out);
            out.push_str("\"}");
        }
    }
    out.push('}');
    out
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
        let start_ms = match item.get("start_ms") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::Number(n))
                if n.is_finite() && *n >= 0.0 && *n <= (u32::MAX as f64) && n.fract() == 0.0 =>
            {
                Some(*n as u32)
            }
            _ => return None,
        };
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
    static WRITES: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let payload = serialize_cache_entry(found, now_secs);

    let seq = WRITES.fetch_add(1, Ordering::Relaxed);
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(".{}-{}.tmp", std::process::id(), seq));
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

/// Two-phase directory pruner:
/// 1. Scans `.json` filenames with zero `stat()` calls; exits immediately when `<= max_files`.
/// 2. Only when over `max_files`, fetches `mtime` and uses O(N) partial selection to evict oldest.
fn prune_cache_dir(dir: &Path, keep_path: &Path, max_files: usize) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut saw_keep = false;
    for entry in entries.flatten() {
        let p = entry.path();
        let is_json = p
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("json"))
            .unwrap_or(false);
        if !is_json {
            continue;
        }
        if p == keep_path {
            saw_keep = true;
            continue;
        }
        candidates.push(p);
    }

    let total = candidates.len() + if saw_keep { 1 } else { 0 };
    if total <= max_files {
        return;
    }

    let mut files: Vec<(SystemTime, PathBuf)> = candidates
        .into_iter()
        .map(|p| {
            let modified = fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (modified, p)
        })
        .collect();

    let to_remove = (total - max_files).min(files.len());
    if to_remove == 0 {
        return;
    }
    // O(N) partial selection puts the `to_remove` oldest files in `files[..to_remove]`
    files.select_nth_unstable_by_key(to_remove - 1, |(mtime, _)| *mtime);
    for (_, p) in files.into_iter().take(to_remove) {
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_malformed_non_null_start_ms_rejected() {
        let dir = std::env::temp_dir().join(format!(
            "spotirust_lyrics_start_ms_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let now = 1_700_000_000u64;

        let bad_payloads = [
            r#"{"cached_at_epoch_secs":1700000000,"found":{"track_id":"t1","lines":[{"start_ms":"not_a_num","text":"hi"}],"synced":true,"instrumental":false,"source":"lrclib"}}"#,
            r#"{"cached_at_epoch_secs":1700000000,"found":{"track_id":"t1","lines":[{"start_ms":-500,"text":"hi"}],"synced":true,"instrumental":false,"source":"lrclib"}}"#,
            r#"{"cached_at_epoch_secs":1700000000,"found":{"track_id":"t1","lines":[{"start_ms":true,"text":"hi"}],"synced":true,"instrumental":false,"source":"lrclib"}}"#,
            r#"{"cached_at_epoch_secs":1700000000,"found":{"track_id":"t1","lines":[{"start_ms":12.5,"text":"hi"}],"synced":true,"instrumental":false,"source":"lrclib"}}"#,
        ];

        for (i, raw) in bad_payloads.iter().enumerate() {
            let p = dir.join(format!("bad_{i}.json"));
            fs::write(&p, raw).unwrap();
            assert_eq!(
                read_fresh_cache_at(&p, now + 10),
                CacheLookup::Miss,
                "malformed start_ms payload #{i} must be rejected as Miss"
            );
        }

        // Valid null and valid integer start_ms must still succeed
        let ok_path = dir.join("ok.json");
        fs::write(
            &ok_path,
            r#"{"cached_at_epoch_secs":1700000000,"found":{"track_id":"t1","lines":[{"start_ms":null,"text":"unsynced"},{"start_ms":1500,"text":"synced"}],"synced":true,"instrumental":false,"source":"lrclib"}}"#,
        )
        .unwrap();
        match read_fresh_cache_at(&ok_path, now + 10) {
            CacheLookup::Hit(l) => {
                assert_eq!(l.lines[0].start_ms, None);
                assert_eq!(l.lines[1].start_ms, Some(1500));
            }
            other => panic!("expected Hit, got {:?}", other),
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
