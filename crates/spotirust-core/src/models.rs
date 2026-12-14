//! Spotify domain models shared across all SpotiRust crates.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageRef {
    pub url: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlbumSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub release_date: String,
    pub total_tracks: u32,
    pub images: Vec<ImageRef>,
    pub artists: Vec<ArtistSummary>,
}

impl AlbumSummary {
    pub fn best_image_url(&self) -> Option<&str> {
        self.images.first().map(|img| img.url.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Track {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub artists: Vec<ArtistSummary>,
    pub album: AlbumSummary,
    pub duration_ms: u32,
    pub explicit: bool,
    pub is_playable: bool,
    pub preview_url: Option<String>,
    pub track_number: u32,
    pub liked: bool,
}

impl Track {
    pub fn artists_display(&self) -> String {
        let mut out = String::new();
        for (i, artist) in self.artists.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&artist.name);
        }
        out
    }

    pub fn duration_display(&self) -> String {
        format_duration_ms(self.duration_ms)
    }
}

pub fn format_duration_ms(duration_ms: u32) -> String {
    let total_secs = duration_ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{}:{:02}", mins, secs)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub description: String,
    pub owner_name: String,
    pub total_tracks: u32,
    pub images: Vec<ImageRef>,
    pub collaborative: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShowSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub publisher: String,
    pub description: String,
    pub total_episodes: u32,
    pub images: Vec<ImageRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EpisodeSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub description: String,
    pub show_name: String,
    pub release_date: String,
    pub duration_ms: u32,
    pub resume_position_ms: u32,
    pub fully_played: bool,
    pub images: Vec<ImageRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Track,
    Album,
    Playlist,
    Artist,
    Show,
    Episode,
    Radio,
    LikedSongs,
}

impl Default for ContentKind {
    fn default() -> Self {
        ContentKind::Track
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShortcutCard {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub subtitle: String,
    pub kind: ContentKind,
    pub image_url: String,
    pub accent_rgb: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HomeShelf {
    pub id: String,
    pub title: String,
    pub items: Vec<ShortcutCard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HomeFeed {
    pub hero: Option<ShortcutCard>,
    pub shortcuts: Vec<ShortcutCard>,
    pub shelves: Vec<HomeShelf>,
    pub fetched_epoch_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchResults {
    pub query: String,
    pub tracks: Vec<Track>,
    pub artists: Vec<ArtistSummary>,
    pub albums: Vec<AlbumSummary>,
    pub playlists: Vec<PlaylistSummary>,
    pub shows: Vec<ShowSummary>,
    pub total_tracks: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    Context,
    Track,
}

impl Default for RepeatMode {
    fn default() -> Self {
        RepeatMode::Off
    }
}

impl RepeatMode {
    pub fn as_spotify_str(self) -> &'static str {
        match self {
            RepeatMode::Off => "off",
            RepeatMode::Context => "context",
            RepeatMode::Track => "track",
        }
    }

    pub fn from_spotify_str(s: &str) -> Self {
        match s {
            "context" => RepeatMode::Context,
            "track" => RepeatMode::Track,
            _ => RepeatMode::Off,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::Context,
            RepeatMode::Context => RepeatMode::Track,
            RepeatMode::Track => RepeatMode::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConnectDevice {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub is_active: bool,
    pub is_restricted: bool,
    pub volume_percent: u8,
    pub is_local_tv: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaybackContext {
    pub uri: String,
    pub kind: ContentKind,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaybackState {
    pub is_playing: bool,
    pub progress_ms: u32,
    pub track: Option<Track>,
    pub device: Option<ConnectDevice>,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub volume_percent: u8,
    pub context: Option<PlaybackContext>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LyricLine {
    pub start_ms: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Lyrics {
    pub track_id: String,
    pub lines: Vec<LyricLine>,
    pub synced: bool,
    pub instrumental: bool,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JamGuest {
    pub id: String,
    pub display_name: String,
    pub is_host: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JamSession {
    pub session_id: String,
    pub host_name: String,
    pub join_url: String,
    pub guests: Vec<JamGuest>,
    pub allow_guest_volume: bool,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RadioStation {
    pub seed_uri: String,
    pub title: String,
    pub subtitle: String,
    pub image_url: String,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserProfile {
    pub id: String,
    pub display_name: String,
    pub country: String,
    pub product: String,
    pub avatar_url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_track_display_helpers() {
        let track = Track {
            id: "t1".into(),
            uri: "spotify:track:t1".into(),
            name: "Get Lucky".into(),
            artists: vec![
                ArtistSummary {
                    id: "a1".into(),
                    uri: "spotify:artist:a1".into(),
                    name: "Daft Punk".into(),
                },
                ArtistSummary {
                    id: "a2".into(),
                    uri: "spotify:artist:a2".into(),
                    name: "Pharrell Williams".into(),
                },
            ],
            duration_ms: 248_413,
            ..Track::default()
        };
        assert_eq!(track.artists_display(), "Daft Punk, Pharrell Williams");
        assert_eq!(track.duration_display(), "4:08");
        assert_eq!(format_duration_ms(3_725_000), "1:02:05");
    }
}
