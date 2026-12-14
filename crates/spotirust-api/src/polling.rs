//! Adaptive Spotify playback polling scheduler modeled after Spotifast.
//!
//! Intervals:
//! - 4s burst for 10s after any user command or device switch
//! - 15s normal when a remote Spotify Connect device is actively playing
//! - 20s when the local TV player is actively playing
//! - 30s when idle/paused or backgrounded
//! - Immediate poll 1s after the current track's expected end time (at most once per track)

use spotirust_core::models::PlaybackState;
use std::time::{Duration, Instant};

pub const BURST_INTERVAL: Duration = Duration::from_secs(4);
pub const BURST_WINDOW: Duration = Duration::from_secs(10);
pub const REMOTE_ACTIVE_INTERVAL: Duration = Duration::from_secs(15);
pub const LOCAL_TV_ACTIVE_INTERVAL: Duration = Duration::from_secs(20);
pub const IDLE_INTERVAL: Duration = Duration::from_secs(30);
pub const TRACK_END_GRACE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct PollingScheduler {
    burst_until: Option<Instant>,
    last_poll: Option<Instant>,
    track_end_poll_at: Option<Instant>,
    last_track_id: Option<String>,
    track_end_fired: bool,
    backgrounded: bool,
    is_playing: bool,
    is_local_tv: bool,
}

impl Default for PollingScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl PollingScheduler {
    pub fn new() -> Self {
        Self {
            burst_until: None,
            last_poll: None,
            track_end_poll_at: None,
            last_track_id: None,
            track_end_fired: false,
            backgrounded: false,
            is_playing: false,
            is_local_tv: false,
        }
    }

    /// Triggers a 4-second polling burst for the next 10 seconds after a user command.
    pub fn on_user_command(&mut self, now: Instant) {
        self.burst_until = Some(now + BURST_WINDOW);
    }

    /// Triggers a 4-second polling burst for the next 10 seconds after a Connect device switch.
    pub fn on_device_switch(&mut self, now: Instant) {
        self.burst_until = Some(now + BURST_WINDOW);
    }

    /// Marks whether the TV app is currently backgrounded/minimized.
    pub fn set_backgrounded(&mut self, backgrounded: bool) {
        self.backgrounded = backgrounded;
    }

    pub fn is_backgrounded(&self) -> bool {
        self.backgrounded
    }

    /// Records a completed poll response and updates active/local/track-end scheduling.
    ///
    /// Track-end wakeup fires at most **once** per track (`track_end_fired` is reset only when
    /// `track.id` changes), preventing a 1-second 429 loop when `progress_ms >= duration_ms`.
    pub fn on_poll_completed(&mut self, now: Instant, state: Option<&PlaybackState>) {
        // If a scheduled track-end wakeup just executed, mark it fired for this track
        if let Some(end_at) = self.track_end_poll_at {
            if now >= end_at {
                self.track_end_fired = true;
            }
        }
        self.last_poll = Some(now);

        match state {
            Some(st) => {
                self.is_playing = st.is_playing;
                self.is_local_tv = match &st.device {
                    Some(dev) => dev.is_local_tv,
                    None => false,
                };
                if st.is_playing {
                    if let Some(ref track) = st.track {
                        let track_key = if !track.id.is_empty() {
                            track.id.clone()
                        } else {
                            track.uri.clone()
                        };
                        if self.last_track_id.as_deref() != Some(track_key.as_str()) {
                            self.last_track_id = Some(track_key);
                            self.track_end_fired = false;
                        }

                        if self.track_end_fired {
                            self.track_end_poll_at = None;
                        } else if track.duration_ms > st.progress_ms {
                            let remaining_ms = (track.duration_ms - st.progress_ms) as u64;
                            self.track_end_poll_at =
                                Some(now + Duration::from_millis(remaining_ms) + TRACK_END_GRACE);
                        } else {
                            // Track is already at/past duration_ms: schedule at most one grace poll,
                            // and mark fired once that poll completes.
                            self.track_end_poll_at = Some(now + TRACK_END_GRACE);
                        }
                    } else {
                        self.last_track_id = None;
                        self.track_end_fired = false;
                        self.track_end_poll_at = None;
                    }
                } else {
                    self.track_end_poll_at = None;
                }
            }
            None => {
                self.is_playing = false;
                self.is_local_tv = false;
                self.last_track_id = None;
                self.track_end_fired = false;
                self.track_end_poll_at = None;
            }
        }
    }

    /// Returns the active polling interval at `now`.
    pub fn current_interval(&self, now: Instant) -> Duration {
        if self.backgrounded {
            return IDLE_INTERVAL;
        }
        if let Some(until) = self.burst_until {
            if now < until {
                return BURST_INTERVAL;
            }
        }
        if !self.is_playing {
            IDLE_INTERVAL
        } else if self.is_local_tv {
            LOCAL_TV_ACTIVE_INTERVAL
        } else {
            REMOTE_ACTIVE_INTERVAL
        }
    }

    /// Returns the next `Instant` at which a poll should be issued.
    pub fn next_poll_at(&self, now: Instant) -> Instant {
        let last = match self.last_poll {
            Some(t) => t,
            None => return now,
        };
        let scheduled = last + self.current_interval(now);
        if !self.backgrounded && !self.track_end_fired {
            if let Some(end_at) = self.track_end_poll_at {
                if end_at < scheduled {
                    return end_at;
                }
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
}
