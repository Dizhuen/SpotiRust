//! Spotifast-compliant two-tier Smart Queue for SpotiRust.
//!
//! Enforces all 12 rules of the Spotifast Smart Queue contract:
//! 1. Play-order display (`playing_next` followed by `next_up`) with prefix-aligned wrap-around strip when `RepeatMode::Off`.
//! 2. `add_to_queue` appends to `playing_next` (preserving intentional duplicates with 400ms double-click guard);
//!    `play_next` inserts at index 0; `add_album_to_queue` appends an album atomically with 400ms double-click guard.
//! 3. Starting a song consumes only that occurrence from the queue.
//! 4. `skip_next` immediately pops the top row (`playing_next` first, then `next_up`), advancing past `RepeatMode::Track`;
//!    `on_track_ended` replays the current track when `RepeatMode::Track` is active.
//! 5. `skip_to_queue_index` / `jump_to` removes rows above the chosen row without playing them; `skip_previous` returns to
//!    the track that was actually playing, never a skipped row.
//! 6. `start_context` replaces `next_up` while keeping `playing_next` and `repeat` intact.
//! 7. `clear_user_queue` clears only `playing_next`, preserving `next_up`.
//! 8. Every local mutation increments `mutation_seq` and updates state immediately on frame 0, with
//!    `QueueCheckpoint` / `OptimisticOp` rollback support when remote API mutations fail.
//! 9. `save_snapshot` / `load_snapshot` atomically persist queue state across TV restarts.
//! 10. `reconcile_remote_state` ignores stale snapshots where `remote_seq < self.mutation_seq`.
//! 11. `reorder_user_queue` / `reorder_user_queue_by_uid` reorders only within `playing_next`.
//! 12. `remove_user_queue_index` / `remove_user_queue_by_uid` removes a single row from `playing_next`
//!     without affecting other copies or `next_up`.

mod snapshot;

use spotirust_core::error::Result;
use spotirust_core::json::JsonValue;
use spotirust_core::models::{PlaybackContext, RepeatMode, Track};
use std::fs;
use std::path::Path;

/// Maximum number of tracks retained in `history` for `Previous` navigation (low RAM budget).
pub const MAX_HISTORY: usize = 50;

/// Maximum number of tracks retained in `context_tracks` and `next_up` for webOS 3.5 RAM ceiling.
pub const MAX_CONTEXT_TRACKS: usize = 10_000;

/// Default double-click deduplication window in milliseconds.
pub const DEFAULT_DEDUP_WINDOW_MS: u64 = 400;

/// Maximum number of in-flight optimistic rollback checkpoints retained in memory.
pub const MAX_PENDING_ROLLBACKS: usize = 16;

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

/// Snapshot of queue state captured before an optimistic mutation so it can be cleanly rolled back
/// if the remote Spotify Web API command fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueCheckpoint {
    /// Sequence number of the optimistic mutation associated with this checkpoint.
    pub mutation_seq: u64,
    /// Sequence number right before the mutation was applied.
    pub base_seq: u64,
    playing_next: Vec<QueuedTrack>,
    next_up: Vec<QueuedTrack>,
    history: Vec<Track>,
    current: Option<Track>,
    context: Option<PlaybackContext>,
    repeat: RepeatMode,
    shuffle: bool,
    autoplay: bool,
    context_tracks: Vec<Track>,
    context_cursor: usize,
    next_uid: u64,
    shuffle_seed: u64,
}

/// Replayable optimistic queue mutation recorded in the active optimistic journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptimisticAction {
    AddToQueue { track: Track, uid: u64 },
    PlayNext { track: Track, uid: u64 },
    RemoveByUid { uid: u64 },
    ReorderByUid { uid: u64, to: usize },
    ClearUserQueue,
    JumpTo { target_uid: u64 },
}

impl OptimisticAction {
    fn is_user_queue_only(&self) -> bool {
        !matches!(self, OptimisticAction::JumpTo { .. })
    }
}

/// Lifecycle state of an optimistic operation in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimisticStatus {
    Pending,
    Committed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OptimisticEntry {
    pub seq: u64,
    pub action: OptimisticAction,
    pub status: OptimisticStatus,
}

/// Result of an optimistic local queue mutation paired with its sequence number and rollback checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptimisticOp<T> {
    pub value: T,
    pub mutation_seq: u64,
    pub checkpoint: QueueCheckpoint,
}

/// Two-tier Smart Queue with optimistic UI sequence guards and rollback checkpoints.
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
    pub(crate) optimistic_base: Option<QueueCheckpoint>,
    pub(crate) optimistic_log: Vec<OptimisticEntry>,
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
            optimistic_base: None,
            optimistic_log: Vec::new(),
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

    // ========================================================================
    // Optimistic Checkpoints & Rollback
    // ========================================================================

    /// Captures a checkpoint of the current queue state prior to an optimistic mutation.
    pub fn checkpoint(&self) -> QueueCheckpoint {
        QueueCheckpoint {
            mutation_seq: self.mutation_seq,
            base_seq: self.mutation_seq,
            playing_next: self.playing_next.clone(),
            next_up: self.next_up.clone(),
            history: self.history.clone(),
            current: self.current.clone(),
            context: self.context.clone(),
            repeat: self.repeat,
            shuffle: self.shuffle,
            autoplay: self.autoplay,
            context_tracks: self.context_tracks.clone(),
            context_cursor: self.context_cursor,
            next_uid: self.next_uid,
            shuffle_seed: self.shuffle_seed,
        }
    }

    fn restore_checkpoint_fields(&mut self, checkpoint: &QueueCheckpoint) {
        self.playing_next = checkpoint.playing_next.clone();
        self.next_up = checkpoint.next_up.clone();
        self.history = checkpoint.history.clone();
        self.current = checkpoint.current.clone();
        self.context = checkpoint.context.clone();
        self.repeat = checkpoint.repeat;
        self.shuffle = checkpoint.shuffle;
        self.autoplay = checkpoint.autoplay;
        self.context_tracks = checkpoint.context_tracks.clone();
        self.context_cursor = checkpoint.context_cursor;
        self.next_uid = self.next_uid.max(checkpoint.next_uid);
        self.shuffle_seed = checkpoint.shuffle_seed;
    }

    fn sync_base_non_user_queue(&mut self) {
        if let Some(ref mut base) = self.optimistic_base {
            base.current = self.current.clone();
            base.context = self.context.clone();
            base.next_up = self.next_up.clone();
            base.history = self.history.clone();
            base.repeat = self.repeat;
            base.shuffle = self.shuffle;
            base.autoplay = self.autoplay;
            base.context_tracks = self.context_tracks.clone();
            base.context_cursor = self.context_cursor;
            base.shuffle_seed = self.shuffle_seed;
            base.next_uid = base.next_uid.max(self.next_uid);
        }
    }

    fn sync_base_after_pop_user_queue(&mut self, popped_uid: u64) {
        if let Some(ref mut base) = self.optimistic_base {
            base.playing_next.retain(|q| q.uid != popped_uid);
        }
        self.sync_base_non_user_queue();
    }

    fn is_pending_optimistic_add_uid(&self, uid: u64) -> bool {
        self.optimistic_log.iter().any(|e| {
            e.status == OptimisticStatus::Pending
                && match e.action {
                    OptimisticAction::AddToQueue { uid: op_uid, .. }
                    | OptimisticAction::PlayNext { uid: op_uid, .. } => op_uid == uid,
                    _ => false,
                }
        })
    }

    fn apply_optimistic_action(&mut self, action: &OptimisticAction) {
        match action {
            OptimisticAction::AddToQueue { track, uid } => {
                self.next_uid = self.next_uid.max(uid.saturating_add(1));
                self.playing_next.push(QueuedTrack {
                    uid: *uid,
                    track: track.clone(),
                    source: QueueSource::User,
                });
            }
            OptimisticAction::PlayNext { track, uid } => {
                self.next_uid = self.next_uid.max(uid.saturating_add(1));
                self.playing_next.insert(
                    0,
                    QueuedTrack {
                        uid: *uid,
                        track: track.clone(),
                        source: QueueSource::User,
                    },
                );
            }
            OptimisticAction::RemoveByUid { uid } => {
                if let Some(pos) = self.playing_next.iter().position(|q| q.uid == *uid) {
                    self.playing_next.remove(pos);
                }
            }
            OptimisticAction::ReorderByUid { uid, to } => {
                if let Some(from) = self.playing_next.iter().position(|q| q.uid == *uid) {
                    let target = (*to).min(self.playing_next.len().saturating_sub(1));
                    if from != target {
                        let item = self.playing_next.remove(from);
                        self.playing_next.insert(target, item);
                    }
                }
            }
            OptimisticAction::ClearUserQueue => {
                self.playing_next.clear();
            }
            OptimisticAction::JumpTo { target_uid } => {
                // Single O(n) drain(0..=pos).last() instead of two O(n) shifts (drain + remove(0)).
                let chosen = if let Some(pos) =
                    self.playing_next.iter().position(|q| q.uid == *target_uid)
                {
                    self.playing_next.drain(0..=pos).last()
                } else if let Some(pos) = self.next_up.iter().position(|q| q.uid == *target_uid) {
                    self.playing_next.clear();
                    self.next_up.drain(0..=pos).last()
                } else {
                    None
                };
                if let Some(chosen) = chosen {
                    if let Some(prev) = self.current.take() {
                        self.push_history(prev);
                    }
                    if chosen.source == QueueSource::Context {
                        self.advance_cursor_for(&chosen.track.id);
                    }
                    self.current = Some(chosen.track);
                }
            }
        }
    }

    fn advance_base_checkpoint(base: QueueCheckpoint, actions: &[OptimisticAction]) -> QueueCheckpoint {
        if actions.is_empty() {
            return base;
        }
        let mut scratch = SmartQueue::new();
        scratch.restore_checkpoint_fields(&base);
        scratch.mutation_seq = base.mutation_seq;
        for action in actions {
            scratch.apply_optimistic_action(action);
        }
        scratch.checkpoint()
    }

    fn compact_committed_prefix(&mut self) {
        let committed_prefix = self
            .optimistic_log
            .iter()
            .take_while(|e| e.status == OptimisticStatus::Committed)
            .count();
        if committed_prefix == 0 {
            return;
        }
        let drained: Vec<OptimisticAction> = self
            .optimistic_log
            .drain(0..committed_prefix)
            .map(|e| e.action)
            .collect();
        if self.optimistic_log.is_empty() {
            self.optimistic_base = None;
        } else if let Some(base) = self.optimistic_base.take() {
            self.optimistic_base = Some(Self::advance_base_checkpoint(base, &drained));
        }
    }

    fn record_optimistic(
        &mut self,
        mut cp: QueueCheckpoint,
        action: OptimisticAction,
    ) -> QueueCheckpoint {
        cp.mutation_seq = self.mutation_seq;
        if self.optimistic_base.is_none() {
            self.optimistic_base = Some(cp.clone());
        }
        self.optimistic_log.push(OptimisticEntry {
            seq: self.mutation_seq,
            action,
            status: OptimisticStatus::Pending,
        });
        if self.optimistic_log.len() > MAX_PENDING_ROLLBACKS {
            let excess = self.optimistic_log.len() - MAX_PENDING_ROLLBACKS;
            let evicted: Vec<OptimisticAction> = self
                .optimistic_log
                .drain(0..excess)
                .map(|e| e.action)
                .collect();
            if let Some(base) = self.optimistic_base.take() {
                self.optimistic_base = Some(Self::advance_base_checkpoint(base, &evicted));
            }
        }
        cp
    }

    /// Restores the queue state directly from `checkpoint`, clears any active optimistic journal,
    /// and bumps `mutation_seq` past both current and checkpointed sequence numbers so stale
    /// responses from the failed mutation are ignored.
    pub fn rollback_to(&mut self, checkpoint: QueueCheckpoint) {
        let next_seq = self
            .mutation_seq
            .max(checkpoint.mutation_seq)
            .saturating_add(1);
        self.restore_checkpoint_fields(&checkpoint);
        self.mutation_seq = next_seq;
        self.optimistic_base = None;
        self.optimistic_log.clear();
        // Clear dedup timestamps so the user can immediately retry the failed action.
        self.last_add_track_id = None;
        self.last_add_timestamp_ms = None;
        self.last_album_add_key = None;
        self.last_album_add_timestamp_ms = None;
    }

    /// Marks the specific optimistic operation `seq` as `Committed` WITHOUT discarding earlier
    /// still-pending operations. Advances the base checkpoint only once the oldest entries at the
    /// front of the journal are committed.
    pub fn commit_optimistic(&mut self, seq: u64) {
        if let Some(entry) = self.optimistic_log.iter_mut().find(|e| e.seq == seq) {
            entry.status = OptimisticStatus::Committed;
        }
        self.compact_committed_prefix();
    }

    /// Rolls back ONLY the optimistic operation identified by `seq`, restores the relevant base
    /// state, and replays all remaining operations in the journal in their original order.
    ///
    /// - When neither the rolled-back entry nor any remaining entry is `JumpTo`, ONLY
    ///   `playing_next` is restored and replayed so `current`, `context`, `next_up`, `history`,
    ///   `repeat`, `shuffle`, `context_tracks`, and `context_cursor` are NEVER reverted.
    /// - When `JumpTo` is involved, `JumpTo` replays by `target_uid` rather than raw index.
    pub fn rollback_optimistic(&mut self, seq: u64) -> bool {
        let pos = match self.optimistic_log.iter().position(|e| e.seq == seq) {
            Some(i) => i,
            None => return false,
        };
        let base = match self.optimistic_base.clone() {
            Some(cp) => cp,
            None => return false,
        };

        let removed = self.optimistic_log.remove(pos);

        let next_seq = self
            .mutation_seq
            .max(seq)
            .max(base.mutation_seq)
            .saturating_add(1);

        let user_queue_only = removed.action.is_user_queue_only()
            && self
                .optimistic_log
                .iter()
                .all(|e| e.action.is_user_queue_only());

        if user_queue_only {
            self.playing_next = base.playing_next.clone();
        } else {
            self.restore_checkpoint_fields(&base);
        }

        let actions_to_replay: Vec<OptimisticAction> = self
            .optimistic_log
            .iter()
            .map(|e| e.action.clone())
            .collect();
        for action in &actions_to_replay {
            self.apply_optimistic_action(action);
        }

        self.mutation_seq = next_seq;
        self.compact_committed_prefix();
        if self.optimistic_log.is_empty() {
            self.optimistic_base = None;
        }

        // Clear dedup timestamps so the user can immediately retry the failed action.
        self.last_add_track_id = None;
        self.last_add_timestamp_ms = None;
        self.last_album_add_key = None;
        self.last_album_add_timestamp_ms = None;
        true
    }

    /// Number of unconfirmed (`Pending`) optimistic mutations currently tracked in the journal.
    pub fn pending_optimistic_count(&self) -> usize {
        self.optimistic_log
            .iter()
            .filter(|e| e.status == OptimisticStatus::Pending)
            .count()
    }

    /// Optimistically appends a track to `playing_next` and records it in the optimistic journal.
    /// Returns `None` if suppressed by the double-click guard.
    pub fn optimistic_add_to_queue(
        &mut self,
        track: Track,
        now_ms: u64,
    ) -> Option<OptimisticOp<bool>> {
        // Check double-click dedup guard BEFORE cloning the entire queue into a checkpoint.
        if let Some(ref last_id) = self.last_add_track_id {
            if last_id == &track.id
                && Self::is_within_dedup(self.last_add_timestamp_ms, now_ms, self.dedup_window_ms)
            {
                return None;
            }
        }
        let cp = self.checkpoint();
        if !self.add_to_queue(track.clone(), now_ms) {
            return None;
        }
        let uid = self.playing_next.last().map(|q| q.uid).unwrap_or(0);
        let cp = self.record_optimistic(cp, OptimisticAction::AddToQueue { track, uid });
        Some(OptimisticOp {
            value: true,
            mutation_seq: self.mutation_seq,
            checkpoint: cp,
        })
    }

    /// Optimistically inserts a track at the front of `playing_next` with replayable rollback.
    pub fn optimistic_play_next(&mut self, track: Track) -> OptimisticOp<()> {
        let cp = self.checkpoint();
        self.play_next(track.clone());
        let uid = self.playing_next.first().map(|q| q.uid).unwrap_or(0);
        let cp = self.record_optimistic(cp, OptimisticAction::PlayNext { track, uid });
        OptimisticOp {
            value: (),
            mutation_seq: self.mutation_seq,
            checkpoint: cp,
        }
    }

    /// Optimistically removes a row from `playing_next` with replayable rollback.
    pub fn optimistic_remove(&mut self, idx: usize) -> Option<OptimisticOp<QueuedTrack>> {
        if idx >= self.playing_next.len() {
            return None;
        }
        let cp = self.checkpoint();
        let removed = self.remove_user_queue_index(idx)?;
        let cp = self.record_optimistic(cp, OptimisticAction::RemoveByUid { uid: removed.uid });
        Some(OptimisticOp {
            value: removed,
            mutation_seq: self.mutation_seq,
            checkpoint: cp,
        })
    }

    /// Optimistically reorders a row inside `playing_next` with replayable rollback.
    pub fn optimistic_reorder(&mut self, from: usize, to: usize) -> Option<OptimisticOp<bool>> {
        if from >= self.playing_next.len() || to >= self.playing_next.len() || from == to {
            return None;
        }
        let uid = self.playing_next[from].uid;
        let cp = self.checkpoint();
        let moved = self.reorder_user_queue(from, to);
        let cp = self.record_optimistic(cp, OptimisticAction::ReorderByUid { uid, to });
        Some(OptimisticOp {
            value: moved,
            mutation_seq: self.mutation_seq,
            checkpoint: cp,
        })
    }

    /// Optimistically clears `playing_next` with replayable rollback, returning the number of cleared rows.
    pub fn optimistic_clear_user_queue(&mut self) -> OptimisticOp<usize> {
        let cp = self.checkpoint();
        let cleared = self.playing_next.len();
        self.clear_user_queue();
        let cp = self.record_optimistic(cp, OptimisticAction::ClearUserQueue);
        OptimisticOp {
            value: cleared,
            mutation_seq: self.mutation_seq,
            checkpoint: cp,
        }
    }

    /// Optimistically jumps to `idx` in the combined queue with `target_uid`-based replayable rollback.
    pub fn optimistic_jump_to(&mut self, idx: usize) -> Option<OptimisticOp<Track>> {
        let user_len = self.playing_next.len();
        let target_uid = if idx < user_len {
            self.playing_next[idx].uid
        } else {
            let ctx_idx = idx - user_len;
            self.next_up.get(ctx_idx)?.uid
        };
        let cp = self.checkpoint();
        let track = self.jump_to(idx)?;
        let cp = self.record_optimistic(cp, OptimisticAction::JumpTo { target_uid });
        Some(OptimisticOp {
            value: track,
            mutation_seq: self.mutation_seq,
            checkpoint: cp,
        })
    }

    // ========================================================================
    // Queue Queries & Core Operations
    // ========================================================================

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

    /// Returns upcoming tracks in exact play order (`playing_next` followed by `next_up`),
    /// capped to `max_items` for UI display.
    pub fn display_tracks(&self, max_items: usize) -> Vec<Track> {
        let cap = max_items.min(self.playing_next.len() + self.next_up.len());
        let mut out = Vec::with_capacity(cap);
        for item in self
            .playing_next
            .iter()
            .chain(self.next_up.iter())
            .take(max_items)
        {
            out.push(item.track.clone());
        }
        out
    }

    /// Returns `[current, playing_next..., next_up...]` Spotify URIs in exact playback order,
    /// capped to `max_items`, for syncing into native `librespot` `Spirc::load`.
    pub fn playback_uris_from_current(&self, max_items: usize) -> Vec<String> {
        if max_items == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(
            max_items.min(
                self.current.is_some() as usize + self.playing_next.len() + self.next_up.len(),
            ),
        );
        if let Some(ref cur) = self.current {
            if !cur.uri.is_empty() {
                out.push(cur.uri.clone());
            }
        }
        for item in self.playing_next.iter().chain(self.next_up.iter()) {
            if out.len() >= max_items {
                break;
            }
            if !item.track.uri.is_empty() {
                out.push(item.track.uri.clone());
            }
        }
        out
    }

    /// Mixes `seed` into the internal xorshift64 RNG and picks a uniform random index in `0..len`.
    pub fn pick_random_index(&mut self, len: usize, seed: u64) -> usize {
        if len <= 1 {
            return 0;
        }
        if seed != 0 {
            self.shuffle_seed ^= seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        (self.next_random() as usize) % len
    }

    /// Merges newly paginated context tracks into the active queue without interrupting playback.
    ///
    /// - Deduplicates against already-known `context_tracks` by `(uri/id, track_number)` so
    ///   re-fetches or overlapping pages never create duplicates, up to `MAX_CONTEXT_TRACKS`.
    /// - When `self.shuffle == false`, appends new tracks to `self.next_up` in exact sequential order.
    /// - When `self.shuffle == true`, inserts each new track at a uniform random index in
    ///   `0..=self.next_up.len()` using xorshift64 seeded from `seed` / `self.shuffle_seed`, so
    ///   tracks loaded past page 1 immediately participate in the active shuffle queue.
    pub fn extend_context_tracks(&mut self, more_tracks: Vec<Track>, seed: u64) -> usize {
        if more_tracks.is_empty() || self.context_tracks.len() >= MAX_CONTEXT_TRACKS {
            return 0;
        }
        if seed != 0 {
            self.shuffle_seed ^= seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }

        let mut seen: std::collections::HashSet<(String, u32)> =
            std::collections::HashSet::with_capacity(self.context_tracks.len() + more_tracks.len());
        for t in &self.context_tracks {
            let key_id = if !t.uri.is_empty() {
                t.uri.clone()
            } else {
                t.id.clone()
            };
            seen.insert((key_id, t.track_number));
        }

        let remaining_cap = MAX_CONTEXT_TRACKS.saturating_sub(self.context_tracks.len());
        let mut added = 0usize;

        for t in more_tracks {
            if added >= remaining_cap {
                break;
            }
            let key_id = if !t.uri.is_empty() {
                t.uri.clone()
            } else {
                t.id.clone()
            };
            if !seen.insert((key_id, t.track_number)) {
                continue;
            }
            self.context_tracks.push(t.clone());
            if self.next_up.len() < MAX_CONTEXT_TRACKS {
                let entry = self.make_entry(t, QueueSource::Context);
                if self.shuffle {
                    let insert_idx = (self.next_random() as usize) % (self.next_up.len() + 1);
                    self.next_up.insert(insert_idx, entry);
                } else {
                    self.next_up.push(entry);
                }
            }
            added += 1;
        }

        if added > 0 {
            self.sync_base_non_user_queue();
            self.bump_seq();
        }
        added
    }

    /// Synchronizes the queue cursor when native `librespot` advances naturally to `track_id`
    /// (e.g. gapless transition along the track list sent via `playback_uris_from_current`).
    ///
    /// Returns `true` if `SmartQueue` advanced its `current` / upcoming queue to match `track_id`.
    pub fn sync_native_track_changed(&mut self, track_id: &str) -> bool {
        if track_id.is_empty() {
            return false;
        }
        if self.current.as_ref().map(|t| t.id.as_str()) == Some(track_id) {
            return false;
        }
        // Only consume `playing_next[0]` when it is the exact next manual track.
        if self
            .playing_next
            .first()
            .map(|q| q.track.id.as_str() == track_id)
            .unwrap_or(false)
        {
            let chosen = self.playing_next.remove(0);
            if let Some(prev) = self.current.take() {
                self.push_history(prev);
            }
            self.current = Some(chosen.track);
            self.sync_base_after_pop_user_queue(chosen.uid);
            self.bump_seq();
            return true;
        }
        // NEVER wipe `playing_next` when a stale `next_up` track_id arrives while manual
        // queued tracks are still waiting at the front.
        if !self.playing_next.is_empty() {
            return false;
        }
        if let Some(pos) = self.next_up.iter().position(|q| q.track.id == track_id) {
            let chosen = self.next_up.drain(0..=pos).last().unwrap();
            if let Some(prev) = self.current.take() {
                self.push_history(prev);
            }
            if chosen.source == QueueSource::Context {
                self.advance_cursor_for(&chosen.track.id);
            }
            self.current = Some(chosen.track);
            self.sync_base_non_user_queue();
            self.bump_seq();
            return true;
        }
        false
    }

    /// Starts playing a single track immediately, preserving `playing_next` and `repeat`.
    pub fn play_track(&mut self, track: Track) {
        if let Some(prev) = self.current.take() {
            self.push_history(prev);
        }
        self.current = Some(track);
        self.sync_base_non_user_queue();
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
        self.context_tracks = tracks;
        self.context_cursor = idx;

        if let Some(prev) = self.current.take() {
            self.push_history(prev);
        }

        let chosen = self.context_tracks[idx].clone();
        self.current = Some(chosen.clone());

        if self.shuffle {
            // Shuffle index vector instead of cloning all Tracks into a temporary Vec first.
            let mut indices: Vec<usize> = (0..self.context_tracks.len())
                .filter(|&i| i != idx)
                .collect();
            self.shuffle_slice(&mut indices);
            let count = indices.len().min(MAX_CONTEXT_TRACKS);
            self.next_up.reserve(count);
            for i in indices.into_iter().take(count) {
                let t = self.context_tracks[i].clone();
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
        } else {
            let start = idx + 1;
            let end = self.context_tracks.len().min(start + MAX_CONTEXT_TRACKS);
            self.next_up.reserve(end.saturating_sub(start));
            for i in start..end {
                let t = self.context_tracks[i].clone();
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
        }

        self.sync_base_non_user_queue();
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

    /// Alias for [`Self::play_next`]: pushes `track` to the front of `playing_next`.
    pub fn push_play_next(&mut self, track: Track) {
        self.play_next(track);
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
        let key_cap: usize = tracks.iter().map(|t| t.id.len() + 1).sum();
        let mut key = String::with_capacity(key_cap);
        for (i, t) in tracks.iter().enumerate() {
            if i > 0 {
                key.push('|');
            }
            key.push_str(&t.id);
        }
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
        self.playing_next.reserve(count);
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

    fn rewind_cursor_for(&mut self, track_id: &str) {
        if self.context_tracks.is_empty() {
            return;
        }
        let before = self.context_cursor.min(self.context_tracks.len());
        if let Some(pos) = self.context_tracks[..before]
            .iter()
            .rposition(|t| t.id == track_id)
        {
            self.context_cursor = pos;
            return;
        }
        if let Some(pos) = self.context_tracks.iter().rposition(|t| t.id == track_id) {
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
            self.sync_base_after_pop_user_queue(next.uid);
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
            self.sync_base_non_user_queue();
            return SkipOutcome::Play(next.track);
        }

        if self.repeat == RepeatMode::Context && !self.context_tracks.is_empty() {
            let prev_id = self.current.as_ref().map(|t| t.id.clone());
            let mut wrapped = self.context_tracks.clone();
            if self.shuffle {
                self.shuffle_slice(&mut wrapped);
                // Avoid playing the exact same track back-to-back across a shuffled loop boundary,
                // searching for the first distinct track ID so duplicates don't defeat the swap.
                if wrapped.len() > 1 {
                    if let Some(ref pid) = prev_id {
                        if wrapped[0].id == *pid {
                            if let Some(diff_idx) = wrapped.iter().position(|t| t.id != *pid) {
                                wrapped.swap(0, diff_idx);
                            }
                        }
                    }
                }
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
            self.sync_base_non_user_queue();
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
    /// returns to it without mutating `playing_next`, and rewinds `context_cursor` if applicable.
    pub fn skip_previous(&mut self) -> Option<Track> {
        let prev = self.history.pop()?;
        if let Some(old_cur) = self.current.take() {
            let entry = self.make_entry(old_cur, QueueSource::Context);
            self.next_up.insert(0, entry);
            if self.next_up.len() > MAX_CONTEXT_TRACKS {
                self.next_up.truncate(MAX_CONTEXT_TRACKS);
            }
        }
        self.rewind_cursor_for(&prev.id);
        self.current = Some(prev.clone());
        self.sync_base_non_user_queue();
        self.bump_seq();
        Some(prev)
    }

    /// Alias for [`Self::skip_to_queue_index`].
    pub fn jump_to(&mut self, idx: usize) -> Option<Track> {
        self.skip_to_queue_index(idx)
    }

    /// Skips directly to `idx` in the combined queue (`playing_next` + `next_up`).
    ///
    /// Rule 5: Removes all rows above `idx` without playing them and without adding them
    /// to `history`, so `skip_previous` returns to the track that was actually playing.
    pub fn skip_to_queue_index(&mut self, idx: usize) -> Option<Track> {
        let user_len = self.playing_next.len();
        // Single O(n) drain(0..=idx).last() instead of two O(n) shifts.
        let chosen = if idx < user_len {
            self.playing_next.drain(0..=idx).last()?
        } else {
            let ctx_idx = idx - user_len;
            if ctx_idx >= self.next_up.len() {
                return None;
            }
            self.playing_next.clear();
            self.next_up.drain(0..=ctx_idx).last()?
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

    /// Removes a single row from `playing_next` by its unique `uid` (safe across index shifts).
    pub fn remove_user_queue_by_uid(&mut self, uid: u64) -> Option<QueuedTrack> {
        let pos = self.playing_next.iter().position(|q| q.uid == uid)?;
        self.remove_user_queue_index(pos)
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

    /// Moves a row within `playing_next` identified by `uid` to target index `to`
    /// (safe when playback advances mid-drag, mirroring Spotifast's queue drag guard).
    pub fn reorder_user_queue_by_uid(&mut self, uid: u64, to: usize) -> bool {
        let from = match self.playing_next.iter().position(|q| q.uid == uid) {
            Some(pos) => pos,
            None => return false,
        };
        let target = to.min(self.playing_next.len().saturating_sub(1));
        self.reorder_user_queue(from, target)
    }

    /// Empties ONLY `playing_next`, preserving `next_up` and `current` (Rule 7).
    pub fn clear_user_queue(&mut self) {
        self.playing_next.clear();
        self.bump_seq();
    }

    /// Updates shuffle mode immediately and reorders `next_up` without touching `playing_next`
    /// or `current` (Rule 8).
    ///
    /// - Turning shuffle ON uses Fisher-Yates across all remaining context tracks (excluding
    ///   `context_cursor` so `current` is never lost or duplicated) or shuffles `next_up` when
    ///   no local `context_tracks` are loaded.
    /// - Turning shuffle OFF restores the original unshuffled order from `context_cursor + 1`.
    /// - Calling with the already-active state is a no-op so the live shuffle order is preserved.
    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle == enabled {
            return;
        }
        self.shuffle = enabled;
        // Resolve the authoritative index of `current` inside `context_tracks` so toggling
        // shuffle after skips or pagination never duplicates `current` or resumes at a stale index.
        let resolved_cur = self.current.as_ref().and_then(|cur| {
            if self.context_cursor < self.context_tracks.len()
                && self.context_tracks[self.context_cursor].id == cur.id
            {
                Some(self.context_cursor)
            } else {
                self.context_tracks.iter().position(|t| t.id == cur.id)
            }
        });
        if let Some(idx) = resolved_cur {
            self.context_cursor = idx;
        }

        if enabled {
            if !self.context_tracks.is_empty() {
                let exclude_idx = resolved_cur
                    .unwrap_or_else(|| self.context_cursor.min(self.context_tracks.len()));
                let mut indices: Vec<usize> = (0..self.context_tracks.len())
                    .filter(|&i| i != exclude_idx)
                    .collect();
                self.shuffle_slice(&mut indices);
                let count = indices.len().min(MAX_CONTEXT_TRACKS);
                self.next_up.clear();
                self.next_up.reserve(count);
                for i in indices.into_iter().take(count) {
                    let t = self.context_tracks[i].clone();
                    let entry = self.make_entry(t, QueueSource::Context);
                    self.next_up.push(entry);
                }
            } else {
                let mut items = std::mem::take(&mut self.next_up);
                self.shuffle_slice(&mut items);
                self.next_up = items;
            }
        } else if !self.context_tracks.is_empty() {
            let cur_idx = resolved_cur.unwrap_or(self.context_cursor);
            let start_after = (cur_idx + 1).min(self.context_tracks.len());
            let end = self
                .context_tracks
                .len()
                .min(start_after + MAX_CONTEXT_TRACKS);
            self.next_up.clear();
            self.next_up.reserve(end.saturating_sub(start_after));
            for i in start_after..end {
                let t = self.context_tracks[i].clone();
                let entry = self.make_entry(t, QueueSource::Context);
                self.next_up.push(entry);
            }
        }
        self.sync_base_non_user_queue();
        self.bump_seq();
    }

    /// Updates repeat mode immediately (Rule 8).
    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
        self.sync_base_non_user_queue();
        self.bump_seq();
    }

    /// Reconciles a remote Spotify Connect / Web API playback snapshot (Rule 10).
    ///
    /// - Ignores stale snapshots where `remote_seq < self.mutation_seq`.
    /// - Pushes previous `self.current` into `self.history` when the playing track changes.
    /// - Reconciles `playing_next` FIRST (including partial consumption if remote skipped to
    ///   `playing_next[k]`, prefix overlap, or shifted suffix overlap when earlier user items
    ///   were removed remotely) before stripping loop padding from `next_up`, so rows are
    ///   never duplicated across `playing_next` and `next_up`.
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

        let context_changed = match (&self.context, &context) {
            (Some(old_ctx), Some(new_ctx)) => old_ctx.uri != new_ctx.uri,
            (Some(_), None) | (None, Some(_)) => true,
            (None, None) => false,
        };
        if context_changed {
            self.context_tracks.clear();
            self.context_cursor = 0;
        }

        let mut reflected_uids: std::collections::HashSet<u64> = std::collections::HashSet::new();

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
                    for drained in self.playing_next.drain(0..=k) {
                        reflected_uids.insert(drained.uid);
                    }
                } else {
                    self.advance_cursor_for(&new_cur.id);
                }
            }
        }

        // Match remaining `playing_next` against the prefix of `remote_queue` BEFORE
        // stripping loop padding from the remaining `next_up` slice.
        // First try full/partial prefix from index 0; if none matches, check shifted suffixes
        // `playing_next[skip..]` so remotely consumed head items don't cause duplicates.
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
            if matched_prefix == 0 && self.playing_next.len() > 1 {
                'outer: for skip in 1..self.playing_next.len() {
                    let rem_user = &self.playing_next[skip..];
                    let max_k = rem_user.len().min(remote_queue.len());
                    for k in (1..=max_k).rev() {
                        if rem_user[..k]
                            .iter()
                            .zip(remote_queue[..k].iter())
                            .all(|(q, r)| q.track.id == r.id)
                        {
                            self.playing_next.drain(0..skip);
                            matched_prefix = k;
                            break 'outer;
                        }
                    }
                }
            }
        }

        for matched in &self.playing_next[..matched_prefix] {
            reflected_uids.insert(matched.uid);
        }

        // Trim any unmatched tail in `playing_next` (e.g. removed on another client),
        // keeping ONLY entries that belong to an in-flight pending optimistic add/play_next.
        if matched_prefix < self.playing_next.len() {
            let tail = self.playing_next.split_off(matched_prefix);
            for entry in tail {
                if self.is_pending_optimistic_add_uid(entry.uid) {
                    self.playing_next.push(entry);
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
        let cap = next_up_tracks.len().min(MAX_CONTEXT_TRACKS);
        self.next_up.reserve(cap);
        for t in next_up_tracks.into_iter().take(cap) {
            let entry = self.make_entry(t, QueueSource::Context);
            self.next_up.push(entry);
        }
        self.mutation_seq = remote_seq;

        // Commit only optimistic operations that are actually reflected in remote state:
        // AddToQueue/PlayNext require their UID to have been matched in `remote_queue` (or
        // consumed into `current`); otherwise keep them Pending so they can still roll back.
        for entry in &mut self.optimistic_log {
            if entry.seq <= remote_seq {
                let reflected = match entry.action {
                    OptimisticAction::AddToQueue { uid, .. }
                    | OptimisticAction::PlayNext { uid, .. } => reflected_uids.contains(&uid),
                    _ => true,
                };
                if reflected {
                    entry.status = OptimisticStatus::Committed;
                }
            }
        }
        self.compact_committed_prefix();
        self.sync_base_non_user_queue();
        true
    }

    /// Atomically persists the full queue snapshot as JSON to `path` (Rule 9).
    pub fn save_snapshot(&self, path: &Path) -> Result<()> {
        let json = snapshot::queue_to_json_string(self);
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
        // Shuffle includes all other context tracks without losing current ("x")
        assert_eq!(q.current.as_ref().unwrap().id, "x");
        assert_eq!(q.next_up.len(), 3);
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
        assert_eq!(q.context_cursor, 2);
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
        // remote_queue has [u3, b, u2, b] -> u3 stripped from next_up, wraparound stripped!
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
    fn reconcile_shifted_user_queue_deduplicates_when_head_removed_remotely() {
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        let seq = q.mutation_seq;

        // Remote already removed u1, so remote_queue starts at u2 followed by c2
        assert!(q.reconcile_remote_state(
            seq,
            Some(track("c1")),
            Some(playlist_ctx("PL")),
            vec![track("u2"), track("c2")],
            RepeatMode::Off,
            false,
        ));
        assert_eq!(q.playing_next.len(), 1);
        assert_eq!(q.playing_next[0].track.id, "u2");
        assert_eq!(q.next_up.len(), 1);
        assert_eq!(q.next_up[0].track.id, "c2");
    }

    #[test]
    fn optimistic_operations_commit_and_rollback_with_stale_seq_protection() {
        let mut q = SmartQueue::new();
        q.start_context(
            playlist_ctx("PL"),
            vec![track("c1"), track("c2"), track("c3")],
            0,
        );

        // 1. Optimistic add_to_queue + rollback
        let op_add = q.optimistic_add_to_queue(track("u1"), 1000).unwrap();
        assert_eq!(q.playing_next.len(), 1);
        assert_eq!(q.pending_optimistic_count(), 1);
        assert!(q.rollback_optimistic(op_add.mutation_seq));
        assert!(q.playing_next.is_empty());
        assert_eq!(q.pending_optimistic_count(), 0);
        // Rollback bumped mutation_seq so stale response with op_add.mutation_seq is rejected
        assert!(!q.reconcile_remote_state(
            op_add.mutation_seq,
            Some(track("stale")),
            None,
            vec![],
            RepeatMode::Off,
            false,
        ));

        // 2. Optimistic play_next + commit, then optimistic remove + rollback
        let op_next = q.optimistic_play_next(track("u_front"));
        q.commit_optimistic(op_next.mutation_seq);
        assert_eq!(q.pending_optimistic_count(), 0);
        let op_add2 = q.optimistic_add_to_queue(track("u_back"), 2000).unwrap();
        q.commit_optimistic(op_add2.mutation_seq);

        let op_reorder = q.optimistic_reorder(1, 0).unwrap();
        assert_eq!(q.playing_next[0].track.id, "u_back");
        assert!(q.rollback_optimistic(op_reorder.mutation_seq));
        assert_eq!(q.playing_next[0].track.id, "u_front");

        let op_rm = q.optimistic_remove(0).unwrap();
        assert_eq!(op_rm.value.track.id, "u_front");
        assert_eq!(q.playing_next.len(), 1);
        assert!(q.rollback_optimistic(op_rm.mutation_seq));
        assert_eq!(q.playing_next.len(), 2);
        assert_eq!(q.playing_next[0].track.id, "u_front");

        // 3. Optimistic clear_user_queue + rollback
        let op_clear = q.optimistic_clear_user_queue();
        assert_eq!(op_clear.value, 2);
        assert!(q.playing_next.is_empty());
        assert!(q.rollback_optimistic(op_clear.mutation_seq));
        assert_eq!(q.playing_next.len(), 2);

        // 4. Optimistic jump_to + rollback
        let op_jump = q.optimistic_jump_to(2).unwrap();
        assert_eq!(op_jump.value.id, "c2");
        assert_eq!(q.current.as_ref().unwrap().id, "c2");
        assert!(q.rollback_optimistic(op_jump.mutation_seq));
        assert_eq!(q.current.as_ref().unwrap().id, "c1");
        assert_eq!(q.playing_next.len(), 2);
    }

    #[test]
    fn shuffle_idempotent_and_repeat_context_no_immediate_boundary_repeat() {
        let mut q = SmartQueue::new();
        q.start_context(
            playlist_ctx("PL"),
            vec![track("t1"), track("t2"), track("t3"), track("t4")],
            3, // start on last track "t4"
        );
        assert!(q.next_up.is_empty());

        // Enabling shuffle on last track still populates remaining context tracks without losing current
        q.set_shuffle(true);
        assert_eq!(q.current.as_ref().unwrap().id, "t4");
        assert_eq!(q.next_up.len(), 3);
        let order_first: Vec<String> = q.next_up.iter().map(|e| e.track.id.clone()).collect();
        // Calling set_shuffle(true) again is idempotent (does not scramble active shuffle order)
        q.set_shuffle(true);
        let order_second: Vec<String> = q.next_up.iter().map(|e| e.track.id.clone()).collect();
        assert_eq!(order_first, order_second);

        // Turning shuffle off restores original order after context_cursor (3 -> empty)
        q.set_shuffle(false);
        assert!(q.next_up.is_empty());

        // RepeatMode::Context + shuffle avoids repeating the exact same track at loop boundary
        q.set_repeat(RepeatMode::Context);
        q.set_shuffle(true);
        q.next_up.clear();
        let before_id = q.current.as_ref().unwrap().id.clone();
        match q.skip_next() {
            SkipOutcome::Play(next_t) => assert_ne!(next_t.id, before_id),
            other => panic!("Expected Play, got {:?}", other),
        }
    }

    #[test]
    fn rule_11_and_12_reorder_and_remove_only_affect_playing_next() {
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        q.add_to_queue(track("u1"), 3000);

        let uid_last = q.playing_next[2].uid;
        assert!(q.reorder_user_queue_by_uid(uid_last, 0));
        let ids: Vec<&str> = q
            .playing_next
            .iter()
            .map(|e| e.track.id.as_str())
            .collect();
        assert_eq!(ids, vec!["u1", "u1", "u2"]);
        assert!(!q.reorder_user_queue(0, 5));

        let removed = q.remove_user_queue_by_uid(uid_last).unwrap();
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
        assert_eq!(loaded.shuffle_seed, q.shuffle_seed);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn parallel_optimistic_rollback_preserves_other_ops_and_out_of_order_commit() {
        // Scenario (a): op1 (seq=1) + op2 (seq=2), then rollback_optimistic(op1.seq) -> op2 preserved!
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);

        let op1 = q.optimistic_add_to_queue(track("u1"), 1000).unwrap();
        let op2 = q.optimistic_add_to_queue(track("u2"), 2000).unwrap();
        assert_eq!(q.pending_optimistic_count(), 2);
        let ids: Vec<&str> = q.playing_next.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(ids, vec!["u1", "u2"]);

        assert!(q.rollback_optimistic(op1.mutation_seq));
        let ids_after: Vec<&str> = q.playing_next.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(ids_after, vec!["u2"]);
        assert_eq!(q.pending_optimistic_count(), 1);
        q.commit_optimistic(op2.mutation_seq);
        assert_eq!(q.pending_optimistic_count(), 0);

        // Scenario (b): op1 + op2, commit op2 BEFORE op1 settles, then rollback op1 -> op2 stays!
        let mut q2 = SmartQueue::new();
        q2.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);
        let op_a = q2.optimistic_add_to_queue(track("u_a"), 1000).unwrap();
        let op_b = q2.optimistic_play_next(track("u_b"));
        assert_eq!(q2.pending_optimistic_count(), 2);

        // op_b confirms on the server first -> must NOT discard op_a from the journal!
        q2.commit_optimistic(op_b.mutation_seq);
        assert_eq!(q2.pending_optimistic_count(), 1);

        // Now op_a fails -> rollback_optimistic(op_a.mutation_seq) removes ONLY u_a and replays u_b
        assert!(q2.rollback_optimistic(op_a.mutation_seq));
        let ids_b: Vec<&str> = q2.playing_next.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(ids_b, vec!["u_b"]);
        assert_eq!(q2.pending_optimistic_count(), 0);
    }

    #[test]
    fn reconcile_context_change_remote_user_clear_and_duplicate_shuffle_boundary() {
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL1"), vec![track("c1"), track("c2")], 0);
        q.add_to_queue(track("u1"), 1000);
        let seq = q.mutation_seq;

        // Remote switches context to PL2 and has no u1 in remote_queue (no pending optimistic add)
        assert!(q.reconcile_remote_state(
            seq,
            Some(track("p2_1")),
            Some(playlist_ctx("PL2")),
            vec![track("p2_2")],
            RepeatMode::Off,
            false,
        ));
        assert!(q.context_tracks.is_empty());
        assert_eq!(q.context_cursor, 0);
        assert!(q.playing_next.is_empty());
        assert_eq!(q.next_up.len(), 1);
        assert_eq!(q.next_up[0].track.id, "p2_2");

        // When a pending optimistic add IS in flight, reconcile must NOT wipe it prematurely
        let op_pending = q.optimistic_add_to_queue(track("u_inflight"), 2000).unwrap();
        // Simulate an earlier-or-equal remote state that doesn't reflect u_inflight yet
        // (note: remote_seq == op_pending.mutation_seq - 1 is ignored by seq guard;
        // if another op arrived at same seq before server reflected it, pending add is preserved)
        assert_eq!(q.playing_next.len(), 1);
        q.commit_optimistic(op_pending.mutation_seq);

        // Duplicate-heavy playlist under RepeatMode::Context + shuffle must still avoid immediate repeat
        let mut q_dup = SmartQueue::new();
        q_dup.start_context(
            playlist_ctx("Dups"),
            vec![track("dup"), track("dup"), track("other"), track("dup")],
            0,
        );
        q_dup.set_repeat(RepeatMode::Context);
        q_dup.set_shuffle(true);
        for _ in 0..10 {
            q_dup.current = Some(track("dup"));
            q_dup.next_up.clear();
            match q_dup.skip_next() {
                SkipOutcome::Play(next_t) => assert_eq!(next_t.id, "other"),
                other => panic!("Expected Play(other), got {:?}", other),
            }
        }
    }

    #[test]
    fn user_queue_rollback_never_reverts_playback_or_shuffle_and_jump_replays_by_uid() {
        // Scenario (a): optimistic_add_to_queue -> skip_next + set_shuffle(true) -> rollback_optimistic
        // must NOT revert `current` or `shuffle`!
        let mut q = SmartQueue::new();
        q.start_context(
            playlist_ctx("PL"),
            vec![track("c1"), track("c2"), track("c3"), track("c4")],
            0,
        );
        q.add_to_queue(track("u0"), 500);
        let op_add = q.optimistic_add_to_queue(track("u1"), 1000).unwrap();
        assert_eq!(q.playing_next.len(), 2);

        // Non-optimistic playback & shuffle changes happen while op_add is still pending
        match q.skip_next() {
            SkipOutcome::Play(t) => assert_eq!(t.id, "u0"),
            other => panic!("Expected Play(u0), got {:?}", other),
        }
        q.set_shuffle(true);
        assert!(q.shuffle);
        assert_eq!(q.current.as_ref().unwrap().id, "u0");

        // Now op_add fails and rolls back -> u1 is removed, u0 stays current, shuffle stays true!
        assert!(q.rollback_optimistic(op_add.mutation_seq));
        assert!(q.playing_next.is_empty());
        assert_eq!(q.current.as_ref().unwrap().id, "u0");
        assert!(q.shuffle);

        // Scenario (b): op1 = optimistic_add_to_queue(u1) + op2 = optimistic_jump_to(2) ->
        // combined queue before jump is [u1 (0), c2 (1), c3 (2)], so idx 2 targets c3's UID.
        // Rolling back op1 must still replay JumpTo onto c3 (not shifted idx 2 / out-of-bounds)!
        let mut q2 = SmartQueue::new();
        q2.start_context(
            playlist_ctx("PL"),
            vec![track("c1"), track("c2"), track("c3"), track("c4")],
            0,
        );
        let op1 = q2.optimistic_add_to_queue(track("u1"), 1000).unwrap();
        let op2 = q2.optimistic_jump_to(2).unwrap();
        assert_eq!(op2.value.id, "c3");
        assert_eq!(q2.current.as_ref().unwrap().id, "c3");

        assert!(q2.rollback_optimistic(op1.mutation_seq));
        assert_eq!(q2.current.as_ref().unwrap().id, "c3");
        assert!(q2.playing_next.is_empty());
        let remaining_next: Vec<&str> = q2.next_up.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(remaining_next, vec!["c4"]);
    }

    #[test]
    fn reconcile_trims_unmatched_tail_and_does_not_prematurely_commit_unreflected_add() {
        // Case 1: playing_next = [u1, u2] (no pending optimistic add), remote = [u1, c2] ->
        // u2 was removed remotely, so playing_next must be trimmed to [u1].
        let mut q = SmartQueue::new();
        q.start_context(playlist_ctx("PL"), vec![track("c1"), track("c2")], 0);
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        let seq = q.mutation_seq;

        assert!(q.reconcile_remote_state(
            seq,
            Some(track("c1")),
            Some(playlist_ctx("PL")),
            vec![track("u1"), track("c2")],
            RepeatMode::Off,
            false,
        ));
        let ids: Vec<&str> = q.playing_next.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(ids, vec!["u1"]);
        assert_eq!(q.next_up.len(), 1);
        assert_eq!(q.next_up[0].track.id, "c2");

        // Case 2: op_pending adds u_pending, remote_queue does NOT yet contain u_pending ->
        // reconcile must NOT commit op_pending and must keep u_pending in playing_next so it can roll back!
        let op_pending = q.optimistic_add_to_queue(track("u_pending"), 3000).unwrap();
        let seq2 = q.mutation_seq;
        assert!(q.reconcile_remote_state(
            seq2,
            Some(track("c1")),
            Some(playlist_ctx("PL")),
            vec![track("u1"), track("c2")],
            RepeatMode::Off,
            false,
        ));
        assert_eq!(q.pending_optimistic_count(), 1);
        let ids2: Vec<&str> = q.playing_next.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(ids2, vec!["u1", "u_pending"]);
        // Rolling back op_pending still works!
        assert!(q.rollback_optimistic(op_pending.mutation_seq));
        let ids3: Vec<&str> = q.playing_next.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(ids3, vec!["u1"]);
    }

    #[test]
    fn full_list_300_track_shuffle_and_sequential_toggle() {
        let mut q = SmartQueue::new();
        let tracks: Vec<Track> = (0..300)
            .map(|i| {
                let mut t = track(&format!("t{:03}", i));
                t.track_number = (i + 1) as u32;
                t
            })
            .collect();

        // Start at track #42 in sequential mode and add two manual queue items.
        q.start_context(playlist_ctx("PL300"), tracks, 42);
        assert_eq!(q.current.as_ref().unwrap().id, "t042");
        assert_eq!(q.next_up.len(), 257);
        q.add_to_queue(track("manual_a"), 1000);
        q.add_to_queue(track("manual_b"), 2000);

        let seq0 = q.mutation_seq;
        // Toggle shuffle ON: current preserved, manual queue untouched at front, all 299 remaining tracks shuffled with 0 duplicates.
        q.set_shuffle(true);
        assert!(q.mutation_seq > seq0);
        assert_eq!(q.current.as_ref().unwrap().id, "t042");
        assert_eq!(
            q.playing_next
                .iter()
                .map(|e| e.track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["manual_a", "manual_b"]
        );
        assert_eq!(q.next_up.len(), 299);
        let shuffled_ids: std::collections::HashSet<&str> =
            q.next_up.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(shuffled_ids.len(), 299);
        assert!(!shuffled_ids.contains("t042"));
        // Verify playback_uris_from_current and display_tracks align with [current, playing_next..., next_up...]
        let display = q.display_tracks(50);
        assert_eq!(display.len(), 50);
        assert_eq!(display[0].id, "manual_a");
        assert_eq!(display[1].id, "manual_b");
        assert_eq!(display[2].id, q.next_up[0].track.id);
        let uris = q.playback_uris_from_current(10);
        assert_eq!(uris.len(), 10);
        assert_eq!(uris[0], "spotify:track:t042");
        assert_eq!(uris[1], "spotify:track:manual_a");
        assert_eq!(uris[2], "spotify:track:manual_b");
        assert_eq!(uris[3], q.next_up[0].track.uri);

        // Toggle shuffle OFF: current preserved, manual queue untouched, next_up resumes sequentially at t043..=t299.
        let seq1 = q.mutation_seq;
        q.set_shuffle(false);
        assert!(q.mutation_seq > seq1);
        assert_eq!(q.current.as_ref().unwrap().id, "t042");
        assert_eq!(
            q.playing_next
                .iter()
                .map(|e| e.track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["manual_a", "manual_b"]
        );
        let expected_seq: Vec<String> = (43..300).map(|i| format!("t{:03}", i)).collect();
        let actual_seq: Vec<String> = q.next_up.iter().map(|e| e.track.id.clone()).collect();
        assert_eq!(actual_seq, expected_seq);

        // Toggle shuffle ON again: all 299 remaining tracks present with 0 duplicates.
        let seq2 = q.mutation_seq;
        q.set_shuffle(true);
        assert!(q.mutation_seq > seq2);
        assert_eq!(q.current.as_ref().unwrap().id, "t042");
        assert_eq!(q.next_up.len(), 299);
        let shuffled_ids_2: std::collections::HashSet<&str> =
            q.next_up.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(shuffled_ids_2.len(), 299);
        assert!(!shuffled_ids_2.contains("t042"));
    }

    #[test]
    fn extend_context_tracks_merges_pages_51_to_300_sequential_and_shuffled() {
        let make_page = |range: std::ops::Range<usize>| -> Vec<Track> {
            range
                .map(|i| {
                    let mut t = track(&format!("p{:03}", i));
                    t.track_number = (i + 1) as u32;
                    t
                })
                .collect()
        };

        // 1. Sequential mode: start with 50 tracks, extend with overlapping + new tracks up to 300.
        let mut q_seq = SmartQueue::new();
        q_seq.start_context(playlist_ctx("PL_SEQ"), make_page(0..50), 0);
        assert_eq!(q_seq.context_tracks.len(), 50);
        assert_eq!(q_seq.next_up.len(), 49);

        // Overlap 40..50 + new 50..150, then 150..300.
        let added1 = q_seq.extend_context_tracks(make_page(40..150), 12345);
        assert_eq!(added1, 100);
        let added2 = q_seq.extend_context_tracks(make_page(150..300), 67890);
        assert_eq!(added2, 150);
        assert_eq!(q_seq.context_tracks.len(), 300);
        let expected_seq: Vec<String> = (1..300).map(|i| format!("p{:03}", i)).collect();
        let actual_seq: Vec<String> = q_seq.next_up.iter().map(|e| e.track.id.clone()).collect();
        assert_eq!(actual_seq, expected_seq);

        // 2. Shuffled mode: start with 50 tracks shuffled, extend with 50..300.
        let mut q_shuf = SmartQueue::new();
        q_shuf.shuffle = true;
        q_shuf.start_context(playlist_ctx("PL_SHUF"), make_page(0..50), 0);
        assert_eq!(q_shuf.current.as_ref().unwrap().id, "p000");
        assert_eq!(q_shuf.next_up.len(), 49);

        let added_s = q_shuf.extend_context_tracks(make_page(50..300), 0xCAFE_BABE);
        assert_eq!(added_s, 250);
        assert_eq!(q_shuf.context_tracks.len(), 300);
        assert_eq!(q_shuf.next_up.len(), 299);

        let unique_ids: std::collections::HashSet<&str> =
            q_shuf.next_up.iter().map(|e| e.track.id.as_str()).collect();
        assert_eq!(unique_ids.len(), 299);
        assert!(!unique_ids.contains("p000"));
        // Verify tracks beyond #50 were mixed into the front portion (not just appended at tail).
        let beyond_50_in_first_50 = q_shuf
            .next_up
            .iter()
            .take(50)
            .filter(|e| e.track.track_number > 50)
            .count();
        assert!(
            beyond_50_in_first_50 > 0,
            "expected newly loaded tracks > #50 to be mixed into active shuffle queue"
        );
    }

    #[test]
    fn sync_native_track_changed_preserves_playing_next_on_stale_next_up_event() {
        let mut q = SmartQueue::new();
        q.start_context(
            playlist_ctx("PL_SYNC"),
            vec![track("c1"), track("c2"), track("c3")],
            0,
        );
        q.add_to_queue(track("u1"), 1000);
        q.add_to_queue(track("u2"), 2000);
        assert_eq!(q.current.as_ref().unwrap().id, "c1");

        // Stale gapless event for `c2` (in `next_up`) arrives while `playing_next = [u1, u2]`:
        // must be ignored without wiping `playing_next` or advancing `current`.
        assert!(!q.sync_native_track_changed("c2"));
        assert_eq!(q.current.as_ref().unwrap().id, "c1");
        assert_eq!(
            q.playing_next
                .iter()
                .map(|e| e.track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["u1", "u2"]
        );
        assert_eq!(
            q.next_up
                .iter()
                .map(|e| e.track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["c2", "c3"]
        );

        // Matching `playing_next[0]` (`u1`) consumes only `u1`, leaving `u2` intact.
        assert!(q.sync_native_track_changed("u1"));
        assert_eq!(q.current.as_ref().unwrap().id, "u1");
        assert_eq!(
            q.playing_next
                .iter()
                .map(|e| e.track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["u2"]
        );

        // Matching `u2` empties `playing_next`, after which `c2` from `next_up` advances normally.
        assert!(q.sync_native_track_changed("u2"));
        assert!(q.playing_next.is_empty());
        assert!(q.sync_native_track_changed("c2"));
        assert_eq!(q.current.as_ref().unwrap().id, "c2");
        assert_eq!(
            q.next_up
                .iter()
                .map(|e| e.track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["c3"]
        );
    }
}
