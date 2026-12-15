//! Adaptive Spotify playback polling scheduler modeled after Spotifast.
//!
//! Intervals:
//! - 4s burst for 10s after any user command or device switch
//! - 15s normal when a remote Spotify Connect device is actively playing
//! - 20s when the local TV player is actively playing
//! - 30s when idle/paused or backgrounded
//! - Immediate poll 1s after the current track's expected end time (at most once per track)
//! - Bounded exponential backoff (4s..=60s) on network failures without dropping state
//!
//! Synchronization features:
//! - RTT/2 network latency compensation on `progress_ms` (`compensate_rtt_progress_ms`)
//! - Generation counter (`poll_gen`) rejecting stale/out-of-order in-flight responses
//! - Monotonic clock guard preventing backward `Instant` jumps from corrupting scheduling
//! - Detection of external seek, pause, resume, and track changes (`PollSyncEvent`)
//! - Single-shot `track_ended_once` semantics without false positives on rewind or pause

use spotirust_core::models::PlaybackState;
use std::time::{Duration, Instant};

pub const BURST_INTERVAL: Duration = Duration::from_secs(4);
pub const BURST_WINDOW: Duration = Duration::from_secs(10);
pub const REMOTE_ACTIVE_INTERVAL: Duration = Duration::from_secs(15);
pub const LOCAL_TV_ACTIVE_INTERVAL: Duration = Duration::from_secs(20);
pub const IDLE_INTERVAL: Duration = Duration::from_secs(30);
pub const IDLE_BACKOFF_STEP: Duration = Duration::from_secs(45);
pub const IDLE_BACKOFF_MAX: Duration = Duration::from_secs(60);
pub const TRACK_END_GRACE: Duration = Duration::from_secs(1);

/// Base and maximum exponential backoff applied after consecutive poll network failures.
pub const ERROR_BACKOFF_BASE: Duration = Duration::from_secs(4);
pub const ERROR_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Maximum 429 `Retry-After` cooldown accepted by the scheduler.
pub const RATE_LIMIT_MAX: Duration = Duration::from_secs(60);

/// Minimum discrepancy between expected and observed `progress_ms` to classify as an external seek.
pub const EXTERNAL_SEEK_THRESHOLD_MS: u32 = 1_500;

/// Tolerance window at the end of a track when paused to classify as natural track completion.
pub const TRACK_END_MARGIN_MS: u32 = 1_000;

/// Compensates server-reported `progress_ms` for half the HTTP round-trip time (`RTT / 2`).
///
/// - When `is_playing` is `true`, advances `progress_ms` by `rtt / 2` (clamped to `duration_ms`
///   when `duration_ms > 0`).
/// - When `is_playing` is `false` (paused), returns `progress_ms` unchanged.
pub fn compensate_rtt_progress_ms(
    progress_ms: u32,
    duration_ms: u32,
    is_playing: bool,
    rtt: Duration,
) -> u32 {
    if !is_playing {
        return progress_ms;
    }
    let half_rtt_ms = (rtt.as_millis() / 2).min(u32::MAX as u128) as u32;
    let compensated = progress_ms.saturating_add(half_rtt_ms);
    if duration_ms > 0 {
        compensated.min(duration_ms)
    } else {
        compensated
    }
}

/// External playback state transitions detected between consecutive Spotify polls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollSyncEvent {
    TrackChanged {
        previous_track_id: Option<String>,
        new_track_id: Option<String>,
    },
    ExternalPaused,
    ExternalResumed,
    ExternalSeek {
        expected_ms: u32,
        actual_ms: u32,
    },
    TrackEnded {
        track_id: String,
    },
}

/// Summary returned by [`PollingScheduler::on_poll_completed_with_rtt`] and
/// [`PollingScheduler::on_poll_completed_with_gen`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PollSyncReport {
    pub compensated_progress_ms: u32,
    pub events: Vec<PollSyncEvent>,
    /// `true` at most once per track when track-end completion is confirmed.
    pub track_ended_once: bool,
    /// `true` when the response belonged to an outdated `poll_gen` and was discarded.
    pub stale: bool,
}

#[derive(Debug, Clone)]
pub struct PollingScheduler {
    poll_gen: u64,
    burst_until: Option<Instant>,
    last_poll: Option<Instant>,
    track_end_poll_at: Option<Instant>,
    last_track_id: Option<String>,
    last_progress_ms: u32,
    has_polled: bool,
    track_end_fired: bool,
    backgrounded: bool,
    is_playing: bool,
    is_local_tv: bool,
    consecutive_errors: u32,
    idle_polls: u32,
    retry_after_until: Option<Instant>,
}

impl Default for PollingScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl PollingScheduler {
    pub fn new() -> Self {
        Self {
            poll_gen: 0,
            burst_until: None,
            last_poll: None,
            track_end_poll_at: None,
            last_track_id: None,
            last_progress_ms: 0,
            has_polled: false,
            track_end_fired: false,
            backgrounded: false,
            is_playing: false,
            is_local_tv: false,
            consecutive_errors: 0,
            idle_polls: 0,
            retry_after_until: None,
        }
    }

    /// Returns the current poll generation counter.
    pub fn poll_gen(&self) -> u64 {
        self.poll_gen
    }

    /// Starts a new in-flight poll and returns its generation token.
    ///
    /// Pass the returned token to [`on_poll_completed_with_gen`] so any superseded or
    /// out-of-order HTTP responses are safely discarded.
    pub fn begin_poll(&mut self) -> u64 {
        self.poll_gen = self.poll_gen.wrapping_add(1);
        self.poll_gen
    }

    /// Triggers a 4-second polling burst for the next 10 seconds after a user command
    /// and advances `poll_gen` so stale pre-command in-flight responses are ignored.
    pub fn on_user_command(&mut self, now: Instant) {
        self.poll_gen = self.poll_gen.wrapping_add(1);
        self.burst_until = Some(now + BURST_WINDOW);
        self.idle_polls = 0;
    }

    /// Triggers a 4-second polling burst for the next 10 seconds after a Connect device switch
    /// and advances `poll_gen` so stale pre-switch in-flight responses are ignored.
    pub fn on_device_switch(&mut self, now: Instant) {
        self.poll_gen = self.poll_gen.wrapping_add(1);
        self.burst_until = Some(now + BURST_WINDOW);
        self.idle_polls = 0;
    }

    /// Marks whether the TV app is currently backgrounded/minimized.
    pub fn set_backgrounded(&mut self, backgrounded: bool) {
        self.backgrounded = backgrounded;
    }

    pub fn is_backgrounded(&self) -> bool {
        self.backgrounded
    }

    pub fn last_progress_ms(&self) -> u32 {
        self.last_progress_ms
    }

    pub fn last_track_id(&self) -> Option<&str> {
        self.last_track_id.as_deref()
    }

    pub fn is_playing(&self) -> bool {
        self.is_playing
    }

    pub fn track_end_fired(&self) -> bool {
        self.track_end_fired
    }

    pub fn consecutive_errors(&self) -> u32 {
        self.consecutive_errors
    }

    pub fn is_local_tv(&self) -> bool {
        self.is_local_tv
    }

    pub fn idle_polls(&self) -> u32 {
        self.idle_polls
    }

    /// Records an HTTP 429 `Retry-After` response without dropping playback state.
    pub fn on_rate_limited(&mut self, now: Instant, retry_after_secs: u64) {
        let _ = self.on_rate_limited_with_gen(self.poll_gen, now, retry_after_secs);
    }

    /// Generation-checked variant of [`on_rate_limited`]. Returns `false` if `gen` is stale.
    pub fn on_rate_limited_with_gen(
        &mut self,
        gen: u64,
        now: Instant,
        retry_after_secs: u64,
    ) -> bool {
        if gen != self.poll_gen {
            return false;
        }
        let effective_now = match self.last_poll {
            Some(prev) if now < prev => prev,
            _ => now,
        };
        let wait = Duration::from_secs(retry_after_secs.max(1)).min(RATE_LIMIT_MAX);
        let target = effective_now + wait;
        self.last_poll = Some(effective_now);
        self.retry_after_until = match self.retry_after_until {
            Some(existing) if existing > target => Some(existing),
            _ => Some(target),
        };
        true
    }

    /// Records a network error or timeout without resetting playback state (`last_track_id`,
    /// `is_playing`, `last_progress_ms`) and applies bounded exponential backoff.
    pub fn on_poll_failed(&mut self, now: Instant) {
        let _ = self.on_poll_failed_with_gen(self.poll_gen, now);
    }

    /// Generation-checked variant of [`on_poll_failed`]. Returns `false` if `gen` is stale.
    pub fn on_poll_failed_with_gen(&mut self, gen: u64, now: Instant) -> bool {
        if gen != self.poll_gen {
            return false;
        }
        let effective_now = match self.last_poll {
            Some(prev) if now < prev => prev,
            _ => now,
        };
        self.last_poll = Some(effective_now);
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        true
    }

    /// Records a completed poll response (without RTT compensation) and updates scheduling.
    ///
    /// Preserves compatibility by applying against the current `poll_gen`.
    pub fn on_poll_completed(&mut self, now: Instant, state: Option<&PlaybackState>) {
        let _ = self.on_poll_completed_with_gen(self.poll_gen, now, state, Duration::from_secs(0));
    }

    /// Records a completed poll response with measured HTTP `rtt` against the current `poll_gen`.
    pub fn on_poll_completed_with_rtt(
        &mut self,
        now: Instant,
        state: Option<&PlaybackState>,
        rtt: Duration,
    ) -> PollSyncReport {
        self.on_poll_completed_with_gen(self.poll_gen, now, state, rtt)
    }

    /// Records a completed poll response for generation `gen` with measured HTTP `rtt`.
    ///
    /// - If `gen != self.poll_gen`, returns `PollSyncReport { stale: true, .. }` without mutating state.
    /// - Protects against backward clock jumps (`now < last_poll`).
    /// - Compensates `progress_ms` by `rtt / 2` while playing.
    /// - Emits `TrackEnded` strictly when the track genuinely reaches its end (never on rewind or mid-track pause).
    pub fn on_poll_completed_with_gen(
        &mut self,
        gen: u64,
        now: Instant,
        state: Option<&PlaybackState>,
        rtt: Duration,
    ) -> PollSyncReport {
        if gen != self.poll_gen {
            return PollSyncReport {
                compensated_progress_ms: self.last_progress_ms,
                events: Vec::new(),
                track_ended_once: false,
                stale: true,
            };
        }

        let prev_poll = self.last_poll;
        let effective_now = match prev_poll {
            Some(prev) if now < prev => prev,
            _ => now,
        };

        let prev_playing = self.is_playing;
        let prev_progress_ms = self.last_progress_ms;
        let was_polled = self.has_polled;

        let track_end_due_now = match self.track_end_poll_at {
            Some(end_at) => effective_now >= end_at,
            None => false,
        };

        self.last_poll = Some(effective_now);
        self.has_polled = true;
        self.consecutive_errors = 0;
        self.retry_after_until = None;

        let mut report = PollSyncReport::default();

        match state {
            Some(st) => {
                let (new_track_key, duration_ms): (Option<&str>, u32) = match &st.track {
                    Some(track) => {
                        let key = if !track.id.is_empty() {
                            track.id.as_str()
                        } else {
                            track.uri.as_str()
                        };
                        (Some(key), track.duration_ms)
                    }
                    None => (None, 0),
                };

                let compensated =
                    compensate_rtt_progress_ms(st.progress_ms, duration_ms, st.is_playing, rtt);
                report.compensated_progress_ms = compensated;

                let same_track = self.last_track_id.as_deref() == new_track_key;

                if !same_track {
                    let prev_owned = self.last_track_id.take();
                    self.last_track_id = new_track_key.map(String::from);
                    self.track_end_fired = false;
                    if was_polled {
                        report.events.push(PollSyncEvent::TrackChanged {
                            previous_track_id: prev_owned,
                            new_track_id: self.last_track_id.clone(),
                        });
                    }
                } else if st.is_playing
                    && duration_ms > 0
                    && compensated.saturating_add(EXTERNAL_SEEK_THRESHOLD_MS) < duration_ms
                    && self.track_end_fired
                {
                    // External rewind on the same track re-arms track-end detection.
                    self.track_end_fired = false;
                }

                if was_polled && prev_playing && !st.is_playing {
                    report.events.push(PollSyncEvent::ExternalPaused);
                } else if was_polled && !prev_playing && st.is_playing {
                    report.events.push(PollSyncEvent::ExternalResumed);
                }

                if was_polled && same_track && new_track_key.is_some() {
                    let expected_ms = if prev_playing {
                        let elapsed_ms = prev_poll
                            .map(|t| {
                                effective_now
                                    .saturating_duration_since(t)
                                    .as_millis()
                                    .min(u32::MAX as u128) as u32
                            })
                            .unwrap_or(0);
                        let raw_expected = prev_progress_ms.saturating_add(elapsed_ms);
                        if duration_ms > 0 {
                            raw_expected.min(duration_ms)
                        } else {
                            raw_expected
                        }
                    } else {
                        prev_progress_ms
                    };
                    let diff = if compensated >= expected_ms {
                        compensated - expected_ms
                    } else {
                        expected_ms - compensated
                    };
                    if diff >= EXTERNAL_SEEK_THRESHOLD_MS {
                        report.events.push(PollSyncEvent::ExternalSeek {
                            expected_ms,
                            actual_ms: compensated,
                        });
                    }
                }

                if let Some(tid) = new_track_key {
                    let reached_end = duration_ms > 0 && compensated >= duration_ms;
                    let stopped_at_end = duration_ms > 0
                        && !st.is_playing
                        && compensated.saturating_add(TRACK_END_MARGIN_MS) >= duration_ms;

                    // Never fire TrackEnded unconditionally on `track_end_due_now`:
                    // if the user rewound or paused mid-track, `reached_end` and `stopped_at_end`
                    // are both false, so no false TrackEnded is emitted.
                    if !self.track_end_fired
                        && same_track
                        && (reached_end || (track_end_due_now && stopped_at_end))
                    {
                        self.track_end_fired = true;
                        report.track_ended_once = true;
                        report.events.push(PollSyncEvent::TrackEnded {
                            track_id: tid.to_string(),
                        });
                    }
                }

                self.is_playing = st.is_playing;
                self.is_local_tv = match &st.device {
                    Some(dev) => dev.is_local_tv,
                    None => false,
                };
                self.last_progress_ms = compensated;
                if st.is_playing {
                    self.idle_polls = 0;
                } else {
                    self.idle_polls = self.idle_polls.saturating_add(1);
                }

                // Skip redundant 1s track-end grace polls when native librespot (`is_local_tv`)
                // is driving playback locally.
                if st.is_playing && !self.is_local_tv {
                    if new_track_key.is_some() {
                        if self.track_end_fired {
                            self.track_end_poll_at = None;
                        } else if duration_ms > compensated {
                            let remaining_ms = (duration_ms - compensated) as u64;
                            self.track_end_poll_at = Some(
                                effective_now
                                    + Duration::from_millis(remaining_ms)
                                    + TRACK_END_GRACE,
                            );
                        } else {
                            // Track is already at/past duration_ms on first observation:
                            // schedule at most one grace poll, and mark fired once it completes.
                            self.track_end_poll_at = Some(effective_now + TRACK_END_GRACE);
                        }
                    } else {
                        self.last_track_id = None;
                        self.track_end_fired = false;
                        self.track_end_poll_at = None;
                    }
                } else {
                    if !st.is_playing && new_track_key.is_none() {
                        self.last_track_id = None;
                        self.track_end_fired = false;
                    }
                    self.track_end_poll_at = None;
                }
            }
            None => {
                let prev_owned = self.last_track_id.take();
                if was_polled && prev_owned.is_some() {
                    report.events.push(PollSyncEvent::TrackChanged {
                        previous_track_id: prev_owned,
                        new_track_id: None,
                    });
                }
                if was_polled && prev_playing {
                    report.events.push(PollSyncEvent::ExternalPaused);
                }
                self.is_playing = false;
                self.is_local_tv = false;
                self.last_progress_ms = 0;
                self.track_end_fired = false;
                self.track_end_poll_at = None;
                self.idle_polls = self.idle_polls.saturating_add(1);
            }
        }

        report
    }

    fn idle_interval(&self) -> Duration {
        if self.idle_polls <= 2 {
            IDLE_INTERVAL
        } else if self.idle_polls <= 5 {
            IDLE_BACKOFF_STEP
        } else {
            IDLE_BACKOFF_MAX
        }
    }

    /// Returns the active polling interval at `now`, including bounded backoff on errors
    /// and adaptive idle backoff (30s -> 45s -> 60s) when paused/inactive.
    pub fn current_interval(&self, now: Instant) -> Duration {
        if self.consecutive_errors > 0 {
            let shift = (self.consecutive_errors - 1).min(4);
            let backoff = ERROR_BACKOFF_BASE
                .saturating_mul(1u32 << shift)
                .min(ERROR_BACKOFF_MAX);
            if self.backgrounded {
                return backoff.max(IDLE_INTERVAL);
            }
            return backoff;
        }
        if self.backgrounded {
            return self.idle_interval();
        }
        if let Some(until) = self.burst_until {
            if now < until {
                return BURST_INTERVAL;
            }
        }
        if !self.is_playing {
            self.idle_interval()
        } else if self.is_local_tv {
            LOCAL_TV_ACTIVE_INTERVAL
        } else {
            REMOTE_ACTIVE_INTERVAL
        }
    }

    /// Returns the next `Instant` at which a poll should be issued, respecting any
    /// active HTTP 429 `Retry-After` cooldown.
    pub fn next_poll_at(&self, now: Instant) -> Instant {
        let mut scheduled = match self.last_poll {
            Some(last) => {
                let base = last + self.current_interval(now);
                if !self.backgrounded
                    && !self.is_local_tv
                    && !self.track_end_fired
                    && self.consecutive_errors == 0
                {
                    if let Some(end_at) = self.track_end_poll_at {
                        if end_at < base {
                            end_at
                        } else {
                            base
                        }
                    } else {
                        base
                    }
                } else {
                    base
                }
            }
            None => now,
        };
        if let Some(until) = self.retry_after_until {
            if until > scheduled {
                scheduled = until;
            }
        }
        scheduled
    }

    /// Returns `true` if a poll is due at `now`.
    pub fn should_poll(&self, now: Instant) -> bool {
        now >= self.next_poll_at(now)
    }

    /// Returns the remaining duration until the next scheduled poll.
    pub fn time_until_next_poll(&self, now: Instant) -> Duration {
        let next = self.next_poll_at(now);
        if next > now {
            next - now
        } else {
            Duration::from_secs(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_core::models::{ConnectDevice, Track};

    fn make_state(
        track_id: &str,
        is_playing: bool,
        is_local_tv: bool,
        progress_ms: u32,
        duration_ms: u32,
    ) -> PlaybackState {
        PlaybackState {
            is_playing,
            progress_ms,
            track: Some(Track {
                id: track_id.into(),
                duration_ms,
                ..Track::default()
            }),
            device: Some(ConnectDevice {
                id: "d1".into(),
                is_local_tv,
                ..ConnectDevice::default()
            }),
            ..PlaybackState::default()
        }
    }

    #[test]
    fn test_adaptive_polling_intervals_and_single_shot_track_end() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();

        assert!(sched.should_poll(t0));

        // Remote active device -> 15s
        let remote_playing = make_state("t1", true, false, 10_000, 180_000);
        sched.on_poll_completed(t0, Some(&remote_playing));
        assert_eq!(
            sched.current_interval(t0 + Duration::from_secs(1)),
            Duration::from_secs(15)
        );
        assert!(!sched.should_poll(t0 + Duration::from_secs(14)));
        assert!(sched.should_poll(t0 + Duration::from_secs(15)));

        // Local TV player active -> 20s
        let local_playing = make_state("t1", true, true, 10_000, 180_000);
        sched.on_poll_completed(t0, Some(&local_playing));
        assert_eq!(
            sched.current_interval(t0 + Duration::from_secs(1)),
            Duration::from_secs(20)
        );

        // Idle / paused -> 30s
        let paused = make_state("t1", false, false, 10_000, 180_000);
        sched.on_poll_completed(t0, Some(&paused));
        assert_eq!(
            sched.current_interval(t0 + Duration::from_secs(1)),
            Duration::from_secs(30)
        );

        // User command -> 4s burst for 10s
        sched.on_user_command(t0);
        assert_eq!(
            sched.current_interval(t0 + Duration::from_secs(2)),
            Duration::from_secs(4)
        );
        assert_eq!(
            sched.current_interval(t0 + Duration::from_secs(10)),
            Duration::from_secs(30)
        );

        // Track ending in 5s -> immediate wakeup at +6s (5s + 1s grace)
        let t_base = t0 + Duration::from_secs(20);
        let ending_soon = make_state("t1", true, false, 175_000, 180_000);
        sched.on_poll_completed(t_base, Some(&ending_soon));
        assert!(!sched.should_poll(t_base + Duration::from_secs(5)));
        assert!(sched.should_poll(t_base + Duration::from_secs(6)));

        // Once that track-end poll completes with progress_ms >= duration_ms for the SAME track,
        // it MUST NOT fire another 1s track-end poll (falls back to normal 15s)!
        let t_after_end = t_base + Duration::from_secs(6);
        let stuck_at_end = make_state("t1", true, false, 180_000, 180_000);
        sched.on_poll_completed(t_after_end, Some(&stuck_at_end));
        assert!(!sched.should_poll(t_after_end + Duration::from_secs(1)));
        assert!(!sched.should_poll(t_after_end + Duration::from_secs(14)));
        assert!(sched.should_poll(t_after_end + Duration::from_secs(15)));

        // When a NEW track starts, track-end wakeup is re-armed
        let t_next_track = t_after_end + Duration::from_secs(15);
        let new_track_ending = make_state("t2", true, false, 177_000, 180_000);
        sched.on_poll_completed(t_next_track, Some(&new_track_ending));
        assert!(!sched.should_poll(t_next_track + Duration::from_secs(3)));
        assert!(sched.should_poll(t_next_track + Duration::from_secs(4)));
    }

    #[test]
    fn test_rtt_half_compensation_playing_paused_and_clamp() {
        // Playing with 400ms RTT -> +200ms
        assert_eq!(
            compensate_rtt_progress_ms(10_000, 180_000, true, Duration::from_millis(400)),
            10_200
        );
        // Clamped to track duration
        assert_eq!(
            compensate_rtt_progress_ms(179_900, 180_000, true, Duration::from_millis(600)),
            180_000
        );
        // Paused -> zero compensation
        assert_eq!(
            compensate_rtt_progress_ms(10_000, 180_000, false, Duration::from_millis(400)),
            10_000
        );
    }

    #[test]
    fn test_external_seek_pause_resume_track_change_and_single_shot_track_end() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();

        // Initial poll: playing track "t1" at 10_000ms with 200ms RTT -> 10_100ms
        let r0 = sched.on_poll_completed_with_rtt(
            t0,
            Some(&make_state("t1", true, false, 10_000, 180_000)),
            Duration::from_millis(200),
        );
        assert_eq!(r0.compensated_progress_ms, 10_100);
        assert!(r0.events.is_empty());
        assert!(!r0.track_ended_once);
        assert!(!r0.stale);

        // Normal progression after 5s (expected ~15_100ms, actual 15_200ms) -> no seek event
        let t1 = t0 + Duration::from_secs(5);
        let r1 = sched.on_poll_completed_with_rtt(
            t1,
            Some(&make_state("t1", true, false, 15_100, 180_000)),
            Duration::from_millis(200),
        );
        assert!(r1.events.is_empty());

        // External seek forward after 5s (expected ~20_200ms, actual 90_000ms)
        let t2 = t1 + Duration::from_secs(5);
        let r2 = sched.on_poll_completed_with_rtt(
            t2,
            Some(&make_state("t1", true, false, 90_000, 180_000)),
            Duration::from_millis(0),
        );
        assert!(r2.events.contains(&PollSyncEvent::ExternalSeek {
            expected_ms: 20_200,
            actual_ms: 90_000,
        }));

        // External pause
        let t3 = t2 + Duration::from_secs(2);
        let r3 = sched.on_poll_completed_with_rtt(
            t3,
            Some(&make_state("t1", false, false, 92_000, 180_000)),
            Duration::from_millis(200),
        );
        assert!(r3.events.contains(&PollSyncEvent::ExternalPaused));
        // Paused: RTT/2 is NOT added
        assert_eq!(r3.compensated_progress_ms, 92_000);

        // External resume near end (177_000ms, RTT=1000ms -> 177_500ms, remaining=2500ms)
        let t4 = t3 + Duration::from_secs(5);
        let r4 = sched.on_poll_completed_with_rtt(
            t4,
            Some(&make_state("t1", true, false, 177_000, 180_000)),
            Duration::from_millis(1000),
        );
        assert!(r4.events.contains(&PollSyncEvent::ExternalResumed));
        assert_eq!(r4.compensated_progress_ms, 177_500);
        // Track-end poll scheduled at t4 + 2500ms + 1000ms grace = t4 + 3500ms
        assert!(!sched.should_poll(t4 + Duration::from_millis(3400)));
        assert!(sched.should_poll(t4 + Duration::from_millis(3500)));

        // Track-end wakeup fires TrackEnded ONCE
        let t5 = t4 + Duration::from_millis(3500);
        let r5 = sched.on_poll_completed_with_rtt(
            t5,
            Some(&make_state("t1", true, false, 180_000, 180_000)),
            Duration::from_millis(100),
        );
        assert!(r5.track_ended_once);
        assert!(r5
            .events
            .contains(&PollSyncEvent::TrackEnded { track_id: "t1".into() }));

        // Subsequent poll still stuck at end of "t1" MUST NOT fire TrackEnded again (no double skip)
        let t6 = t5 + Duration::from_secs(15);
        let r6 = sched.on_poll_completed_with_rtt(
            t6,
            Some(&make_state("t1", true, false, 180_000, 180_000)),
            Duration::from_millis(100),
        );
        assert!(!r6.track_ended_once);
        assert!(!r6
            .events
            .iter()
            .any(|e| matches!(e, PollSyncEvent::TrackEnded { .. })));

        // Track change to "t2" emits TrackChanged and re-arms single-shot track-end
        let t7 = t6 + Duration::from_secs(15);
        let r7 = sched.on_poll_completed_with_rtt(
            t7,
            Some(&make_state("t2", true, false, 5_000, 200_000)),
            Duration::from_millis(0),
        );
        assert!(r7.events.contains(&PollSyncEvent::TrackChanged {
            previous_track_id: Some("t1".into()),
            new_track_id: Some("t2".into()),
        }));
        assert!(!sched.track_end_fired());
    }

    #[test]
    fn test_no_false_track_ended_on_rewind_or_mid_track_pause() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();

        // Schedule track-end wakeup in 3s + 1s grace = 4s
        sched.on_poll_completed(t0, Some(&make_state("t1", true, false, 177_000, 180_000)));
        assert!(sched.should_poll(t0 + Duration::from_secs(4)));

        // Case 1: At t0 + 4s (track_end_due_now == true), user rewound to 60_000ms!
        // MUST NOT emit TrackEnded; instead emits ExternalSeek and reschedules track_end_poll_at.
        let t1 = t0 + Duration::from_secs(4);
        let r_rewind = sched.on_poll_completed_with_rtt(
            t1,
            Some(&make_state("t1", true, false, 60_000, 180_000)),
            Duration::from_millis(0),
        );
        assert!(!r_rewind.track_ended_once);
        assert!(!r_rewind
            .events
            .iter()
            .any(|e| matches!(e, PollSyncEvent::TrackEnded { .. })));
        assert!(r_rewind
            .events
            .iter()
            .any(|e| matches!(e, PollSyncEvent::ExternalSeek { .. })));
        assert!(!sched.track_end_fired());

        // Case 2: Near end again, then at track_end_due_now user paused mid-track at 150_000ms!
        let t2 = t1 + Duration::from_secs(15);
        sched.on_poll_completed(t2, Some(&make_state("t1", true, false, 178_000, 180_000)));
        let t3 = t2 + Duration::from_secs(3);
        let r_pause = sched.on_poll_completed_with_rtt(
            t3,
            Some(&make_state("t1", false, false, 150_000, 180_000)),
            Duration::from_millis(0),
        );
        assert!(!r_pause.track_ended_once);
        assert!(!r_pause
            .events
            .iter()
            .any(|e| matches!(e, PollSyncEvent::TrackEnded { .. })));
        assert!(r_pause.events.contains(&PollSyncEvent::ExternalPaused));
        assert!(!sched.track_end_fired());
    }

    #[test]
    fn test_stale_poll_gen_discarded_after_user_command_and_out_of_order() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();

        let gen1 = sched.begin_poll();
        let r1 = sched.on_poll_completed_with_gen(
            gen1,
            t0,
            Some(&make_state("t1", true, false, 30_000, 180_000)),
            Duration::from_millis(0),
        );
        assert!(!r1.stale);
        assert_eq!(sched.last_progress_ms(), 30_000);

        // Start in-flight poll gen2, then user issues a command (e.g., pause/seek) BEFORE gen2 returns!
        let gen2 = sched.begin_poll();
        sched.on_user_command(t0 + Duration::from_secs(1));
        assert_ne!(sched.poll_gen(), gen2);

        // Late response from gen2 arrives with old state -> MUST be discarded as stale!
        let r_stale = sched.on_poll_completed_with_gen(
            gen2,
            t0 + Duration::from_secs(2),
            Some(&make_state("t2", false, false, 99_000, 180_000)),
            Duration::from_millis(0),
        );
        assert!(r_stale.stale);
        assert!(r_stale.events.is_empty());
        assert!(!r_stale.track_ended_once);
        // State must be completely untouched
        assert_eq!(sched.last_track_id(), Some("t1"));
        assert!(sched.is_playing());
        assert_eq!(sched.last_progress_ms(), 30_000);

        // Device switch also invalidates in-flight gen3
        let gen3 = sched.begin_poll();
        sched.on_device_switch(t0 + Duration::from_secs(3));
        let r_stale_dev = sched.on_poll_completed_with_gen(
            gen3,
            t0 + Duration::from_secs(4),
            None,
            Duration::from_millis(0),
        );
        assert!(r_stale_dev.stale);
        assert_eq!(sched.last_track_id(), Some("t1"));
    }

    #[test]
    fn test_on_poll_failed_preserves_state_and_applies_bounded_backoff() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();

        sched.on_poll_completed(t0, Some(&make_state("t1", true, false, 45_000, 180_000)));
        assert_eq!(sched.consecutive_errors(), 0);

        // 1st failure -> 4s backoff, state preserved
        let t1 = t0 + Duration::from_secs(15);
        sched.on_poll_failed(t1);
        assert_eq!(sched.consecutive_errors(), 1);
        assert_eq!(sched.last_track_id(), Some("t1"));
        assert!(sched.is_playing());
        assert_eq!(sched.last_progress_ms(), 45_000);
        assert_eq!(sched.current_interval(t1), Duration::from_secs(4));
        assert!(!sched.should_poll(t1 + Duration::from_secs(3)));
        assert!(sched.should_poll(t1 + Duration::from_secs(4)));

        // Repeated failures escalate 8s -> 16s -> 32s -> 60s (capped)
        sched.on_poll_failed(t1 + Duration::from_secs(4));
        assert_eq!(sched.current_interval(t1), Duration::from_secs(8));
        sched.on_poll_failed(t1 + Duration::from_secs(12));
        assert_eq!(sched.current_interval(t1), Duration::from_secs(16));
        sched.on_poll_failed(t1 + Duration::from_secs(28));
        assert_eq!(sched.current_interval(t1), Duration::from_secs(32));
        sched.on_poll_failed(t1 + Duration::from_secs(60));
        assert_eq!(sched.current_interval(t1), Duration::from_secs(60));
        sched.on_poll_failed(t1 + Duration::from_secs(120));
        assert_eq!(sched.current_interval(t1), Duration::from_secs(60));

        // Successful poll resets backoff cleanly without false TrackChanged
        let r_ok = sched.on_poll_completed_with_rtt(
            t1 + Duration::from_secs(180),
            Some(&make_state("t1", true, false, 120_000, 180_000)),
            Duration::from_millis(0),
        );
        assert_eq!(sched.consecutive_errors(), 0);
        assert!(!r_ok
            .events
            .iter()
            .any(|e| matches!(e, PollSyncEvent::TrackChanged { .. })));
    }

    #[test]
    fn test_backward_clock_jump_does_not_regress_last_poll() {
        let t0 = Instant::now();
        let t_later = t0 + Duration::from_secs(30);
        let mut sched = PollingScheduler::new();

        sched.on_poll_completed(
            t_later,
            Some(&make_state("t1", true, false, 50_000, 180_000)),
        );
        // Simulate a backward timestamp (t0 < t_later)
        sched.on_poll_completed(t0, Some(&make_state("t1", true, false, 50_500, 180_000)));

        // Next poll MUST still be anchored to `t_later + 15s`, NOT `t0 + 15s`!
        assert!(!sched.should_poll(t_later + Duration::from_secs(14)));
        assert!(sched.should_poll(t_later + Duration::from_secs(15)));
    }

    #[test]
    fn test_adaptive_idle_backoff_and_reset_on_activity() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();
        let paused = make_state("t1", false, false, 10_000, 180_000);

        // First 2 idle polls -> 30s
        sched.on_poll_completed(t0, Some(&paused));
        assert_eq!(sched.current_interval(t0), Duration::from_secs(30));
        sched.on_poll_completed(t0 + Duration::from_secs(30), Some(&paused));
        assert_eq!(sched.current_interval(t0 + Duration::from_secs(30)), Duration::from_secs(30));

        // 3rd idle poll -> 45s
        sched.on_poll_completed(t0 + Duration::from_secs(60), Some(&paused));
        assert_eq!(sched.current_interval(t0 + Duration::from_secs(60)), Duration::from_secs(45));

        // 6th idle poll -> capped at 60s
        for i in 0..3u64 {
            sched.on_poll_completed(t0 + Duration::from_secs(105 + i * 45), Some(&paused));
        }
        assert_eq!(sched.idle_polls(), 6);
        assert_eq!(sched.current_interval(t0 + Duration::from_secs(240)), Duration::from_secs(60));

        // User command resets idle backoff immediately
        sched.on_user_command(t0 + Duration::from_secs(250));
        assert_eq!(sched.idle_polls(), 0);
        assert_eq!(sched.current_interval(t0 + Duration::from_secs(251)), BURST_INTERVAL);
    }

    #[test]
    fn test_rate_limit_retry_after_cooldown() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();
        sched.on_poll_completed(t0, Some(&make_state("t1", true, false, 10_000, 180_000)));

        // 429 with Retry-After: 40 overrides normal 15s interval and preserves state
        let t1 = t0 + Duration::from_secs(15);
        sched.on_rate_limited(t1, 40);
        assert_eq!(sched.last_track_id(), Some("t1"));
        assert!(!sched.should_poll(t1 + Duration::from_secs(39)));
        assert!(sched.should_poll(t1 + Duration::from_secs(40)));

        // Successful poll clears cooldown
        sched.on_poll_completed(
            t1 + Duration::from_secs(40),
            Some(&make_state("t1", true, false, 50_000, 180_000)),
        );
        assert!(sched.should_poll(t1 + Duration::from_secs(55)));
    }

    #[test]
    fn test_local_tv_skips_redundant_track_end_grace_poll() {
        let t0 = Instant::now();
        let mut sched = PollingScheduler::new();
        // Local TV player with 3s left on track -> should wait full 20s interval, not 4s grace poll
        let local_ending = make_state("t1", true, true, 177_000, 180_000);
        sched.on_poll_completed(t0, Some(&local_ending));
        assert!(sched.is_local_tv());
        assert!(!sched.should_poll(t0 + Duration::from_secs(4)));
        assert!(!sched.should_poll(t0 + Duration::from_secs(19)));
        assert!(sched.should_poll(t0 + Duration::from_secs(20)));
    }
}
