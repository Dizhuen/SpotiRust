//! SHA-256 disk cache for lyrics with separate positive (30-day) and negative (7-day) TTLs,
//! stale outage fallback (`previously_found`), 512 KB read cap, and 200-file pruning.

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
