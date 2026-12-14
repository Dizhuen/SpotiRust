//! Spotifast-compliant two-tier Smart Queue for SpotiRust.
//!
//! Enforces all 12 rules of the Spotifast Smart Queue contract:
//! 1. Play-order display (`playing_next` followed by `next_up`) with prefix-aligned wrap-around strip when `RepeatMode::Off`.
//! 2. `add_to_queue` appends to `playing_next` (preserving intentional duplicates with 400ms double-click guard);
//!    `play_next` inserts at index 0; `add_album_to_queue` appends an album atomically with 400ms double-click guard.
//! 3. Starting a song consumes only that occurrence from the queue.
//! 4. `skip_next` immediately pops the top row (`playing_next` first, then `next_up`), advancing past `RepeatMode::Track`;
//!    `on_track_ended` replays the current track when `RepeatMode::Track` is active.
//! 5. `skip_to_queue_index` removes rows above the chosen row without playing them; `skip_previous` returns to
//!    the track that was actually playing, never a skipped row.
//! 6. `start_context` replaces `next_up` while keeping `playing_next` and `repeat` intact.
//! 7. `clear_user_queue` clears only `playing_next`, preserving `next_up`.
//! 8. Every local mutation increments `mutation_seq` and updates state immediately on frame 0.
//! 9. `save_snapshot` / `load_snapshot` atomically persist queue state across TV restarts.
//! 10. `reconcile_remote_state` ignores stale snapshots where `remote_seq < self.mutation_seq`.
//! 11. `reorder_user_queue` reorders only within `playing_next`.
//! 12. `remove_user_queue_index` removes a single row from `playing_next` without affecting other copies or `next_up`.

mod snapshot;

use spotirust_core::error::Result;
use spotirust_core::json::JsonValue;
use spotirust_core::models::{PlaybackContext, RepeatMode, Track};
use std::fs;
use std::path::Path;

/// Maximum number of tracks retained in `history` for `Previous` navigation (low RAM budget).
pub const MAX_HISTORY: usize = 50;

/// Maximum number of tracks retained in `context_tracks` and `next_up` for webOS 3.5 RAM ceiling.
pub const MAX_CONTEXT_TRACKS: usize = 500;

/// Default double-click deduplication window in milliseconds.
pub const DEFAULT_DEDUP_WINDOW_MS: u64 = 400;

/// Origin tier of a queued track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueSource {
    User,
    Context,
    Autoplay,
}

/// A single entry in either `playing_next` or `next_up`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedTrack {
    /// Unique monotonic instance ID so duplicate occurrences can be addressed individually.
    pub uid: u64,
    pub track: Track,
    pub source: QueueSource,
}

/// Outcome returned by `SmartQueue::skip_next` and `SmartQueue::on_track_ended`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipOutcome {
    /// Play this track now.
    Play(Track),
    /// `RepeatMode::Track` is active on natural track completion; replay current track from 0ms.
    ReplayCurrent(Track),
    /// Manual queue and context are finished and `autoplay` is enabled;
    /// caller should fetch recommendations seeded by `seed`.
    NeedAutoplay { seed: Option<Track> },
    /// Queue exhausted and `autoplay` is disabled.
    EndOfQueue,
}

/// Two-tier Smart Queue with optimistic UI sequence guards.
#[derive(Debug, Clone)]
pub struct SmartQueue {
    /// Manually queued tracks (always played before `next_up`; preserves duplicates).
    pub playing_next: Vec<QueuedTrack>,
    /// Remaining tracks from the active context (playlist, album, artist, radio, liked songs).
    pub next_up: Vec<QueuedTrack>,
    /// Bounded playback history (at most `MAX_HISTORY` tracks) for `Previous` navigation.
    pub history: Vec<Track>,
    /// Currently playing (or paused) track.
    pub current: Option<Track>,
    /// Active playback context ("Playing from").
    pub context: Option<PlaybackContext>,
    /// Active repeat mode.
    pub repeat: RepeatMode,
    /// Whether shuffle is enabled for `next_up`.
    pub shuffle: bool,
    /// Whether autoplay triggers when the context finishes.
    pub autoplay: bool,
    /// Monotonic optimistic UI sequence counter incremented on every local mutation.
    pub mutation_seq: u64,
    /// Double-click guard window in milliseconds for `add_to_queue` / `add_album_to_queue`.
    pub dedup_window_ms: u64,

    pub(crate) context_tracks: Vec<Track>,
    pub(crate) context_cursor: usize,
    pub(crate) next_uid: u64,
    pub(crate) last_add_track_id: Option<String>,
    pub(crate) last_add_timestamp_ms: Option<u64>,
    pub(crate) last_album_add_key: Option<String>,
    pub(crate) last_album_add_timestamp_ms: Option<u64>,
    pub(crate) shuffle_seed: u64,
}

impl Default for SmartQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl SmartQueue {
    pub fn new() -> Self {
        Self {
            playing_next: Vec::new(),
            next_up: Vec::new(),
            history: Vec::new(),
            current: None,
            context: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            autoplay: true,
            mutation_seq: 0,
            dedup_window_ms: DEFAULT_DEDUP_WINDOW_MS,
            context_tracks: Vec::new(),
            context_cursor: 0,
            next_uid: 1,
            last_add_track_id: None,
            last_add_timestamp_ms: None,
            last_album_add_key: None,
            last_album_add_timestamp_ms: None,
            shuffle_seed: 0x9e37_79b9_7f4a_7c15,
        }
    }

    fn alloc_uid(&mut self) -> u64 {
        let id = self.next_uid;
        self.next_uid = self.next_uid.wrapping_add(1).max(1);
        id
    }

    fn make_entry(&mut self, track: Track, source: QueueSource) -> QueuedTrack {
        let uid = self.alloc_uid();
        QueuedTrack { uid, track, source }
    }

    fn bump_seq(&mut self) {
        self.mutation_seq = self.mutation_seq.saturating_add(1);
    }

    fn push_history(&mut self, track: Track) {
        self.history.push(track);
        if self.history.len() > MAX_HISTORY {
            let excess = self.history.len() - MAX_HISTORY;
            self.history.drain(0..excess);
        }
    }

    fn is_within_dedup(prev_ts: Option<u64>, now_ms: u64, window_ms: u64) -> bool {
        match prev_ts {
            Some(prev) if now_ms >= prev => (now_ms - prev) < window_ms,
            _ => false,
        }
    }

    fn next_random(&mut self) -> u64 {
        let mut x = self.shuffle_seed;
        if x == 0 {
            x = 0x9e37_79b9_7f4a_7c15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.shuffle_seed = x;
        x
    }

    fn shuffle_slice<T>(&mut self, items: &mut [T]) {
        if items.len() <= 1 {
            return;
        }
        for i in (1..items.len()).rev() {
            let j = (self.next_random() as usize) % (i + 1);
            items.swap(i, j);
        }
    }

    /// Returns the combined upcoming play order: `playing_next` followed by `next_up`.
    pub fn combined_queue(&self) -> Vec<&QueuedTrack> {
        let mut out = Vec::with_capacity(self.playing_next.len() + self.next_up.len());
        for item in &self.playing_next {
            out.push(item);
        }
        for item in &self.next_up {
            out.push(item);
        }
        out
    }

    /// Total number of upcoming tracks across both tiers.
    pub fn total_upcoming(&self) -> usize {
        self.playing_next.len() + self.next_up.len()
    }

    /// Starts playing a single track immediately, preserving `playing_next` and `repeat`.
    pub fn play_track(&mut self, track: Track) {
        if let Some(prev) = self.current.take() {
            self.push_history(prev);
        }
        self.current = Some(track);
        self.bump_seq();
    }

    /// Starts a playback context (playlist, album, artist, radio, liked songs) at `start_index`.
    ///
    /// Rule 6: Replaces `next_up` with the new collection while keeping `playing_next`
    /// and the current `repeat` mode intact. Caps stored tracks to `MAX_CONTEXT_TRACKS`.
    pub fn start_context(
        &mut self,
        ctx: PlaybackContext,
        mut tracks: Vec<Track>,
        start_index: usize,
    ) -> Option<Track> {
        self.context = Some(ctx);
        self.next_up.clear();

        if tracks.is_empty() {
            self.context_tracks.clear();
            self.context_cursor = 0;
            self.bump_seq();
            return None;
        }

        let idx = if start_index < tracks.len() {
            start_index
        } else {
            0
        };

        // Enforce webOS 3.5 RAM ceiling on stored context tracks while preserving `idx`.
        if tracks.len() > MAX_CONTEXT_TRACKS {
            let end = (idx + MAX_CONTEXT_TRACKS).min(tracks.len());
            let start = end.saturating_sub(MAX_CONTEXT_TRACKS);
            let adjusted_idx = idx - start;
            let capped: Vec<Track> = tracks.drain(start..end).collect();
            return self.start_context_inner(capped, adjusted_idx);
        }

        self.start_context_inner(tracks, idx)
    }

    fn start_context_inner(&mut self, tracks: Vec<Track>, idx: usize) -> Option<Track> {
        self.context_tracks = tracks.clone();
        self.context_cursor = idx;

        if let Some(prev) = self.current.take() {
            self.push_history(prev);
        }

        let chosen = tracks[idx].clone();
        self.current = Some(chosen.clone());

        if self.shuffle {
            let mut rest: Vec<Track> = tracks
                .into_iter()
                .enumerate()
                .filter(|(i, _)| *i != idx)
                .map(|(_, t)| t)
                .collect();
            self.shuffle_slice(&mut rest);
            for t in rest.into_iter().take(MAX_CONTEXT_TRACKS) {
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
        } else {
            for t in tracks.into_iter().skip(idx + 1).take(MAX_CONTEXT_TRACKS) {
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
        }

        self.bump_seq();
        Some(chosen)
    }

    /// Appends a track to the end of `playing_next` (before `next_up`).
    ///
    /// Rule 2: Guards against accidental double-clicks within `dedup_window_ms` (default 400ms),
    /// while still allowing intentional duplicate queuing outside that window.
    /// Returns `true` if the track was added, `false` if suppressed by the double-click guard.
    pub fn add_to_queue(&mut self, track: Track, now_ms: u64) -> bool {
        if let Some(ref last_id) = self.last_add_track_id {
            if last_id == &track.id
                && Self::is_within_dedup(self.last_add_timestamp_ms, now_ms, self.dedup_window_ms)
            {
                return false;
            }
        }
        self.last_add_track_id = Some(track.id.clone());
        self.last_add_timestamp_ms = Some(now_ms);
        let entry = self.make_entry(track, QueueSource::User);
        self.playing_next.push(entry);
        self.bump_seq();
        true
    }

    /// Inserts a track at the very front of `playing_next` (index 0) without interrupting `current`.
    /// Preserves duplicate occurrences as separate entries.
    pub fn play_next(&mut self, track: Track) {
        let entry = self.make_entry(track, QueueSource::User);
        self.playing_next.insert(0, entry);
        self.bump_seq();
    }

    /// Inserts a selection of tracks at the front of `playing_next` in their displayed order,
    /// without interrupting `current`.
    pub fn play_next_batch(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let mut entries = Vec::with_capacity(tracks.len());
        for t in tracks {
            entries.push(self.make_entry(t, QueueSource::User));
        }
        let existing = std::mem::take(&mut self.playing_next);
        entries.extend(existing);
        self.playing_next = entries;
        self.bump_seq();
    }

    /// Appends all tracks of an album (or selection) in order to `playing_next`,
    /// preserving any repeated tracks, with a 400ms double-click guard.
    pub fn add_album_to_queue(&mut self, tracks: Vec<Track>, now_ms: u64) -> usize {
        if tracks.is_empty() {
            return 0;
        }
        let key = tracks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<&str>>()
            .join("|");
        if let Some(ref last_key) = self.last_album_add_key {
            if last_key == &key
                && Self::is_within_dedup(
                    self.last_album_add_timestamp_ms,
                    now_ms,
                    self.dedup_window_ms,
                )
            {
                return 0;
            }
        }
        self.last_album_add_key = Some(key);
        self.last_album_add_timestamp_ms = Some(now_ms);

        let count = tracks.len();
        for t in tracks {
            let entry = self.make_entry(t, QueueSource::User);
            self.playing_next.push(entry);
        }
        self.bump_seq();
        count
    }

    /// Inserts a track at a specific position inside `playing_next` (Rule 11: drag from elsewhere).
    pub fn insert_user_queue_at(&mut self, index: usize, track: Track) {
        let pos = index.min(self.playing_next.len());
        let entry = self.make_entry(track, QueueSource::User);
        self.playing_next.insert(pos, entry);
        self.bump_seq();
    }

    /// Appends autoplay recommendation tracks to `next_up` (capped to `MAX_CONTEXT_TRACKS`).
    pub fn append_autoplay_tracks(&mut self, tracks: Vec<Track>) -> usize {
        let remaining_cap = MAX_CONTEXT_TRACKS.saturating_sub(self.next_up.len());
        if tracks.is_empty() || remaining_cap == 0 {
            return 0;
        }
        let mut added = 0;
        for t in tracks.into_iter().take(remaining_cap) {
            let entry = self.make_entry(t, QueueSource::Autoplay);
            self.next_up.push(entry);
            added += 1;
        }
        self.bump_seq();
        added
    }

    fn advance_cursor_for(&mut self, track_id: &str) {
        if self.context_tracks.is_empty() {
            return;
        }
        // Prefer the next occurrence at or after `context_cursor + 1`, else wrap search.
        let after = self.context_cursor.saturating_add(1);
        if after < self.context_tracks.len() {
            if let Some(rel) = self.context_tracks[after..]
                .iter()
                .position(|t| t.id == track_id)
            {
                self.context_cursor = after + rel;
                return;
            }
        }
        if let Some(pos) = self.context_tracks.iter().position(|t| t.id == track_id) {
            self.context_cursor = pos;
        }
    }

    /// Advances playback to the next track immediately when the user presses Next (Rule 3 & Rule 4).
    ///
    /// Unlike `on_track_ended()`, user-initiated `skip_next()` ALWAYS advances past `RepeatMode::Track`.
    pub fn skip_next(&mut self) -> SkipOutcome {
        self.advance_internal(false)
    }

    /// Handles natural track completion (Rule 3 & Rule 4).
    ///
    /// Replays `current` when `RepeatMode::Track` is active; otherwise advances identically to `skip_next()`.
    pub fn on_track_ended(&mut self) -> SkipOutcome {
        self.advance_internal(true)
    }

    fn advance_internal(&mut self, respect_repeat_track: bool) -> SkipOutcome {
        self.bump_seq();

        if respect_repeat_track && self.repeat == RepeatMode::Track {
            if let Some(cur) = self.current.clone() {
                return SkipOutcome::ReplayCurrent(cur);
            }
        }

        if !self.playing_next.is_empty() {
            let next = self.playing_next.remove(0);
            if let Some(prev) = self.current.take() {
                self.push_history(prev);
            }
            self.current = Some(next.track.clone());
            return SkipOutcome::Play(next.track);
        }

        if !self.next_up.is_empty() {
            let next = self.next_up.remove(0);
            if let Some(prev) = self.current.take() {
                self.push_history(prev);
            }
            if next.source == QueueSource::Context {
                self.advance_cursor_for(&next.track.id);
            }
            self.current = Some(next.track.clone());
            return SkipOutcome::Play(next.track);
        }

        if self.repeat == RepeatMode::Context && !self.context_tracks.is_empty() {
            let mut wrapped = self.context_tracks.clone();
            if self.shuffle {
                self.shuffle_slice(&mut wrapped);
            }
            for t in wrapped.into_iter().take(MAX_CONTEXT_TRACKS) {
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
            let next = self.next_up.remove(0);
            if let Some(prev) = self.current.take() {
                self.push_history(prev);
            }
            self.context_cursor = 0;
            self.advance_cursor_for(&next.track.id);
            self.current = Some(next.track.clone());
            return SkipOutcome::Play(next.track);
        }

        if self.autoplay {
            return SkipOutcome::NeedAutoplay {
                seed: self.current.clone(),
            };
        }

        if let Some(prev) = self.current.take() {
            self.push_history(prev);
        }
        SkipOutcome::EndOfQueue
    }

    /// Navigates back to the most recently played track in `history`.
    ///
    /// Pushes the previously current track to the front of `next_up` so pressing Next
    /// returns to it without mutating `playing_next`.
    pub fn skip_previous(&mut self) -> Option<Track> {
        let prev = self.history.pop()?;
        if let Some(old_cur) = self.current.take() {
            let entry = self.make_entry(old_cur, QueueSource::Context);
            self.next_up.insert(0, entry);
            if self.next_up.len() > MAX_CONTEXT_TRACKS {
                self.next_up.truncate(MAX_CONTEXT_TRACKS);
            }
        }
        self.current = Some(prev.clone());
        self.bump_seq();
        Some(prev)
    }

    /// Skips directly to `idx` in the combined queue (`playing_next` + `next_up`).
    ///
    /// Rule 5: Removes all rows above `idx` without playing them and without adding them
    /// to `history`, so `skip_previous` returns to the track that was actually playing.
    pub fn skip_to_queue_index(&mut self, idx: usize) -> Option<Track> {
        let user_len = self.playing_next.len();
        let chosen = if idx < user_len {
            self.playing_next.drain(0..idx);
            self.playing_next.remove(0)
        } else {
            let ctx_idx = idx - user_len;
            if ctx_idx >= self.next_up.len() {
                return None;
            }
            self.playing_next.clear();
            self.next_up.drain(0..ctx_idx);
            self.next_up.remove(0)
        };

        if let Some(prev) = self.current.take() {
            self.push_history(prev);
        }
        if chosen.source == QueueSource::Context {
            self.advance_cursor_for(&chosen.track.id);
        }
        self.current = Some(chosen.track.clone());
        self.bump_seq();
        Some(chosen.track)
    }

    /// Removes a single row from `playing_next` by index (Rule 12).
    /// Other copies of the same track and `next_up` remain untouched.
    pub fn remove_user_queue_index(&mut self, idx: usize) -> Option<QueuedTrack> {
        if idx >= self.playing_next.len() {
            return None;
        }
        let removed = self.playing_next.remove(idx);
        self.bump_seq();
        Some(removed)
    }

    /// Moves a row within `playing_next` from `from` to `to` (Rule 11).
    /// Only operates on `playing_next`; returns `false` if either index is out of bounds.
    pub fn reorder_user_queue(&mut self, from: usize, to: usize) -> bool {
        let len = self.playing_next.len();
        if from >= len || to >= len {
            return false;
        }
        if from != to {
            let item = self.playing_next.remove(from);
            self.playing_next.insert(to, item);
            self.bump_seq();
        }
        true
    }

    /// Empties ONLY `playing_next`, preserving `next_up` and `current` (Rule 7).
    pub fn clear_user_queue(&mut self) {
        self.playing_next.clear();
        self.bump_seq();
    }

    /// Updates shuffle mode immediately and reorders `next_up` without touching `playing_next` (Rule 8).
    /// When `enabled == false`, restores unshuffled order from `context_cursor + 1`.
    pub fn set_shuffle(&mut self, enabled: bool) {
        self.shuffle = enabled;
        if enabled {
            let mut items = std::mem::take(&mut self.next_up);
            self.shuffle_slice(&mut items);
            self.next_up = items;
        } else if !self.context_tracks.is_empty() {
            let start_after = (self.context_cursor + 1).min(self.context_tracks.len());
            self.next_up.clear();
            let remaining: Vec<Track> = self
                .context_tracks
                .iter()
                .skip(start_after)
                .take(MAX_CONTEXT_TRACKS)
                .cloned()
                .collect();
            for t in remaining {
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
        }
        self.bump_seq();
    }

    /// Updates repeat mode immediately (Rule 8).
    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
        self.bump_seq();
    }

    /// Reconciles a remote Spotify Connect / Web API playback snapshot (Rule 10).
    ///
    /// - Ignores stale snapshots where `remote_seq < self.mutation_seq`.
    /// - Pushes previous `self.current` into `self.history` when the playing track changes.
    /// - Reconciles `playing_next` FIRST (including partial consumption if remote skipped to
    ///   `playing_next[k]` or partial prefix overlap with `remote_queue`) before stripping
    ///   loop padding from the remaining `next_up` slice, so rows are never duplicated.
    pub fn reconcile_remote_state(
        &mut self,
        remote_seq: u64,
        current: Option<Track>,
        context: Option<PlaybackContext>,
        remote_queue: Vec<Track>,
        repeat: RepeatMode,
        shuffle: bool,
    ) -> bool {
        if remote_seq < self.mutation_seq {
            return false;
        }

        let track_changed = match (&self.current, &current) {
            (Some(old_cur), Some(new_cur)) => old_cur.id != new_cur.id,
            (None, Some(_)) => true,
            _ => false,
        };

        if track_changed {
            if let Some(prev) = self.current.take() {
                self.push_history(prev);
            }
            // If remote jumped to `playing_next[k]`, consume `0..=k` from `playing_next` (Rule 3 & 5).
            if let Some(ref new_cur) = current {
                if let Some(k) = self
                    .playing_next
                    .iter()
                    .position(|q| q.track.id == new_cur.id)
                {
                    self.playing_next.drain(0..=k);
                }
            }
        }

        // Match the longest prefix of remaining `playing_next` against `remote_queue` BEFORE
        // stripping loop padding from the remaining `next_up` slice.
        let mut matched_prefix = 0usize;
        if !self.playing_next.is_empty() && !remote_queue.is_empty() {
            let max_overlap = self.playing_next.len().min(remote_queue.len());
            for k in (1..=max_overlap).rev() {
                if self.playing_next[..k]
                    .iter()
                    .zip(remote_queue[..k].iter())
                    .all(|(q, r)| q.track.id == r.id)
                {
                    matched_prefix = k;
                    break;
                }
            }
        }

        let remaining_remote: Vec<Track> = remote_queue.into_iter().skip(matched_prefix).collect();
        let current_id = current.as_ref().map(|t| t.id.as_str());
        let next_up_tracks = strip_loop_padding(remaining_remote, current_id, repeat);

        self.current = current;
        self.context = context;
        self.repeat = repeat;
        self.shuffle = shuffle;
        self.next_up.clear();
        for t in next_up_tracks.into_iter().take(MAX_CONTEXT_TRACKS) {
            let entry = self.make_entry(t, QueueSource::Context);
            self.next_up.push(entry);
        }
        self.mutation_seq = remote_seq;
        true
    }

    /// Atomically persists the full queue snapshot as JSON to `path` (Rule 9).
    pub fn save_snapshot(&self, path: &Path) -> Result<()> {
        let json = snapshot::queue_to_json(self).to_json_string();
        snapshot::atomic_write(path, json.as_bytes())
    }

    /// Loads a persisted queue snapshot from `path` (Rule 9).
    pub fn load_snapshot(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)?;
        let val = JsonValue::parse(&text)?;
        snapshot::queue_from_json(&val)
    }
}

/// Strips Spotify's wrap-around queue padding when `repeat == RepeatMode::Off` (Rule 1).
///
/// Uses Spotifast's `drop_wraparound` prefix-alignment check: only truncates at `at` when
/// `remote_queue[at..]` matches the prefix of `[current_id, ...remote_queue]`, so legitimate
/// duplicate tracks in a playlist (e.g. `[A, B, A, C, D]`) are NEVER truncated.
pub fn strip_loop_padding(
    mut remote_queue: Vec<Track>,
    current_id: Option<&str>,
    repeat: RepeatMode,
) -> Vec<Track> {
    if repeat != RepeatMode::Off {
        return remote_queue;
    }
    let cid = match current_id {
        Some(id) if !id.is_empty() => id,
        _ => return remote_queue,
    };

    let mut order: Vec<&str> = Vec::with_capacity(remote_queue.len() + 1);
    order.push(cid);
    for t in &remote_queue {
        order.push(t.id.as_str());
    }

    let mut cut: Option<usize> = None;
    for at in 0..remote_queue.len() {
        if remote_queue[at].id == cid {
            let tail_len = remote_queue.len() - at;
            let matches_prefix = remote_queue[at..]
                .iter()
                .zip(order[..tail_len].iter())
                .all(|(t, expected_id)| t.id == *expected_id);
            if matches_prefix {
                cut = Some(at);
                break;
            }
        }
    }

    if let Some(at) = cut {
        remote_queue.truncate(at);
    }
    remote_queue
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_core::models::{AlbumSummary, ArtistSummary, ContentKind};

    fn track(id: &str) -> Track {
        Track {
            id: id.to_string(),
            uri: format!("spotify:track:{}", id),
            name: format!("Track {}", id),
            artists: vec![ArtistSummary {
                id: format!("a_{}", id),
                uri: format!("spotify:artist:a_{}", id),
                name: format!("Artist {}", id),
            }],
            album: AlbumSummary {
                id: "alb1".to_string(),
                uri: "spotify:album:alb1".to_string(),
                name: "Album 1".to_string(),
                ..AlbumSummary::default()
            },
            duration_ms: 180_000,
            is_playable: true,
            ..Track::default()
        }
    }

    fn playlist_ctx(name: &str) -> PlaybackContext {
        PlaybackContext {
            uri: format!("spotify:playlist:{}", name),
            kind: ContentKind::Playlist,
            title: name.to_string(),
        }
    }

    #[test]
    fn rule_1_play_order_and_drop_wraparound_preserves_legitimate_duplicates() {
        let mut q = SmartQueue::new();
        q.start_context(
            playlist_ctx("PL1"),
            vec![track("c1"), track("c2"), track("c3")],
            0,
        );
        assert!(q.add_to_queue(track("u1"), 1000));
        let order: Vec<&str> = q
            .combined_queue()
            .iter()
            .map(|e| e.track.id.as_str())
            .collect();
        assert_eq!(order, vec!["u1", "c2", "c3"]);

        // True wrap-around: current = "a", remote = [b, c, a, b] -> truncates at [a, b]
        let padded = vec![track("b"), track("c"), track("a"), track("b")];
        let stripped = strip_loop_padding(padded.clone(), Some("a"), RepeatMode::Off);
        let ids: Vec<&str> = stripped.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c"]);

        // Legitimate playlist duplicate [A, B, A, C, D] with current = A, remote = [B, A, C, D]:
        // Must NOT truncate at the second A!
        let dup_playlist = vec![track("a"), track("b"), track("a"), track("c"), track("d")];
        let remote_from_a = dup_playlist[1..].to_vec();
        let kept_dups = strip_loop_padding(remote_from_a, Some("a"), RepeatMode::Off);
        let dup_ids: Vec<&str> = kept_dups.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(dup_ids, vec!["b", "a", "c", "d"]);

        // Single track listed under itself -> empty
        let single_loop = strip_loop_padding(vec![track("a")], Some("a"), RepeatMode::Off);
        assert!(single_loop.is_empty());

        // RepeatMode::Context preserves wrap-around
        let kept = strip_loop_padding(padded, Some("a"), RepeatMode::Context);
        assert_eq!(kept.len(), 4);
    }

    #[test]
    fn rule_2_add_to_queue_and_album_double_click_guards_with_clock_safety() {
        let mut q = SmartQueue::new();
        q.play_track(track("now"));

        // now_ms == 0 must succeed (initial add must never be suppressed)
        assert!(q.add_to_queue(track("dup"), 0));
        // Double-click at 250ms suppressed
        assert!(!q.add_to_queue(track("dup"), 250));
        // Intentional second queue at 450ms succeeds
        assert!(q.add_to_queue(track("dup"), 450));
        // Backward clock does not falsely suppress
        assert!(q.add_to_queue(track("dup"), 100));
        assert_eq!(q.playing_next.len(), 3);

        // Play next inserts at front without interrupting current track
        q.play_next(track("front"));
        assert_eq!(q.current.as_ref().unwrap().id, "now");
        assert_eq!(q.playing_next[0].track.id, "front");

        // Add album with 400ms double-click guard
        let alb = vec![track("alb_1"), track("alb_2"), track("alb_1")];
        assert_eq!(q.add_album_to_queue(alb.clone(), 1000), 3);
        assert_eq!(q.add_album_to_queue(alb.clone(), 1200), 0); // suppressed
        assert_eq!(q.add_album_to_queue(alb, 1450), 3); // allowed
    }

    #[test]
    fn rule_3_and_4_skip_next_advances_past_repeat_track_while_on_track_ended_replays() {
        let mut q = SmartQueue::new();
        q.autoplay = true;
        q.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);
        q.add_to_queue(track("dup"), 1000);
        q.add_to_queue(track("dup"), 2000);

        q.set_repeat(RepeatMode::Track);
        // Natural track completion replays current track
        assert_eq!(q.on_track_ended(), SkipOutcome::ReplayCurrent(track("c1")));
        // User pressing Next advances past RepeatMode::Track and pops playing_next[0]
        assert_eq!(q.skip_next(), SkipOutcome::Play(track("dup")));
        assert_eq!(q.playing_next.len(), 1);
        assert_eq!(q.playing_next[0].track.id, "dup");

        // Next pops second duplicate
        assert_eq!(q.skip_next(), SkipOutcome::Play(track("dup")));
        assert!(q.playing_next.is_empty());

        // Next pops from next_up
        assert_eq!(q.skip_next(), SkipOutcome::Play(track("c2")));
        assert!(q.next_up.is_empty());

        // RepeatMode::Context wraps around context_tracks
        q.set_repeat(RepeatMode::Context);
        assert_eq!(q.skip_next(), SkipOutcome::Play(track("c1")));
        assert_eq!(q.next_up.len(), 1);
        assert_eq!(q.next_up[0].track.id, "c2");

        // RepeatMode::Off -> consume c2 -> triggers NeedAutoplay
        q.set_repeat(RepeatMode::Off);
        assert_eq!(q.skip_next(), SkipOutcome::Play(track("c2")));
        assert_eq!(
            q.skip_next(),
            SkipOutcome::NeedAutoplay {
                seed: Some(track("c2"))
            }
        );

        // With autoplay disabled -> EndOfQueue
        q.autoplay = false;
        assert_eq!(q.skip_next(), SkipOutcome::EndOfQueue);
        assert!(q.current.is_none());
    }

    #[test]
    fn rule_5_skip_to_queue_index_and_set_shuffle_false_with_duplicate_tracks() {
        let mut q = SmartQueue::new();
        // Playlist with duplicate track "x": [x, a, x, b]
        q.start_context(
            playlist_ctx("PL"),
            vec![track("x"), track("a"), track("x"), track("b")],
            0,
        );
        q.skip_next(); // now at index 1 ("a")
        q.skip_next(); // now at index 2 (second "x")
        assert_eq!(q.context_cursor, 2);

        q.set_shuffle(true);
        q.set_shuffle(false);
        // Must restore from context_cursor (2) -> next_up is ["b"], NOT ["a", "x", "b"]!
        let next_ids: Vec<&str> = q.next_up.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(next_ids, vec!["b"]);

        // skip_to_queue_index skips silently without polluting history
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        let prev_history_len = q.history.len();
        let chosen = q.skip_to_queue_index(2).unwrap();
        assert_eq!(chosen.id, "b");
        assert_eq!(q.history.len(), prev_history_len + 1);
        assert_eq!(q.history.last().unwrap().id, "x");
        assert_eq!(q.skip_previous().unwrap().id, "x");
    }

    #[test]
    fn rule_6_and_7_start_context_preserves_user_queue_and_repeat_and_clear_only_clears_user_queue()
    {
        let mut q = SmartQueue::new();
        q.set_repeat(RepeatMode::Context);
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);

        q.start_context(
            playlist_ctx("NewPL"),
            vec![track("n1"), track("n2"), track("n3")],
            0,
        );
        assert_eq!(q.repeat, RepeatMode::Context);
        assert_eq!(q.playing_next.len(), 2);
        assert_eq!(q.playing_next[0].track.id, "u1");
        assert_eq!(q.next_up.len(), 2);
        assert_eq!(q.next_up[0].track.id, "n2");

        q.clear_user_queue();
        assert!(q.playing_next.is_empty());
        assert_eq!(q.next_up.len(), 2);
        assert_eq!(q.next_up[0].track.id, "n2");
    }

    #[test]
    fn rule_8_and_10_reconcile_partial_playing_next_history_and_loop_padding() {
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL"), vec![track("a"), track("b")], 0);
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        q.add_to_queue(track("u3"), 3000);
        let seq = q.mutation_seq;

        // Stale snapshot ignored
        assert!(!q.reconcile_remote_state(
            seq - 1,
            Some(track("stale")),
            None,
            vec![],
            RepeatMode::Off,
            false,
        ));

        // Remote skipped directly to u2 (consuming u1 and u2 from playing_next),
        // remote_queue has [u3, b, u2, u3] -> u3 stripped from next_up, wraparound stripped!
        assert!(q.reconcile_remote_state(
            seq,
            Some(track("u2")),
            Some(playlist_ctx("PL")),
            vec![track("u3"), track("b"), track("u2"), track("b")],
            RepeatMode::Off,
            false,
        ));
        // Previous track "a" pushed to history
        assert_eq!(q.history.last().unwrap().id, "a");
        // Only u3 remains in playing_next
        assert_eq!(q.playing_next.len(), 1);
        assert_eq!(q.playing_next[0].track.id, "u3");
        // next_up has only "b" (no duplicate u3, and loop padding stripped)
        assert_eq!(q.next_up.len(), 1);
        assert_eq!(q.next_up[0].track.id, "b");
    }

    #[test]
    fn rule_11_and_12_reorder_and_remove_only_affect_playing_next() {
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        q.add_to_queue(track("u1"), 3000);

        assert!(q.reorder_user_queue(2, 0));
        let ids: Vec<&str> = q
            .playing_next
            .iter()
            .map(|e| e.track.id.as_str())
            .collect();
        assert_eq!(ids, vec!["u1", "u1", "u2"]);
        assert!(!q.reorder_user_queue(0, 5));

        let removed = q.remove_user_queue_index(0).unwrap();
        assert_eq!(removed.track.id, "u1");
        let ids_after: Vec<&str> = q
            .playing_next
            .iter()
            .map(|e| e.track.id.as_str())
            .collect();
        assert_eq!(ids_after, vec!["u1", "u2"]);
        assert_eq!(q.next_up.len(), 1);
        assert_eq!(q.next_up[0].track.id, "c2");
    }

    #[test]
    fn rule_9_atomic_snapshot_persistence_roundtrip_and_caps() {
        let mut q = SmartQueue::new();
        for i in 0..65 {
            q.play_track(track(&format!("h{}", i)));
        }
        assert_eq!(q.history.len(), MAX_HISTORY);

        let large_ctx: Vec<Track> = (0..600).map(|i| track(&format!("ctx_{}", i))).collect();
        q.start_context(playlist_ctx("LargePL"), large_ctx, 5);
        assert!(q.context_tracks.len() <= MAX_CONTEXT_TRACKS);
        assert!(q.next_up.len() <= MAX_CONTEXT_TRACKS);

        q.add_to_queue(track("u_saved"), 5000);
        q.set_repeat(RepeatMode::Context);
        q.mutation_seq = u64::MAX - 5;

        let path = std::env::temp_dir().join(format!(
            "spotirust_queue_snap_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);

        q.save_snapshot(&path).unwrap();
        let loaded = SmartQueue::load_snapshot(&path).unwrap();

        assert_eq!(loaded.current, q.current);
        assert_eq!(loaded.context, q.context);
        assert_eq!(loaded.playing_next, q.playing_next);
        assert_eq!(loaded.next_up, q.next_up);
        assert_eq!(loaded.history.len(), MAX_HISTORY);
        assert_eq!(loaded.repeat, RepeatMode::Context);
        assert_eq!(loaded.mutation_seq, q.mutation_seq);

        let _ = fs::remove_file(&path);
    }
}
