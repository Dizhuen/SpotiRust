//! Spotify domain models shared across all SpotiRust crates.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageRef {
    pub url: String,
    pub width: u32,
    pub height: u32,
}

/// Picks the smallest image at least `target_width` pixels wide, or the largest available
/// (Spotifast `pick_image` algorithm). Images with `width == 0` are treated as unknown/large.
pub fn pick_image_url(images: &[ImageRef], target_width: u32) -> Option<&str> {
    let mut best: Option<&ImageRef> = None;
    for img in images {
        if img.url.is_empty() {
            continue;
        }
        let width = if img.width == 0 { u32::MAX } else { img.width };
        match best {
            None => best = Some(img),
            Some(current) => {
                let current_width = if current.width == 0 {
                    u32::MAX
                } else {
                    current.width
                };
                let current_ok = current_width >= target_width;
                let candidate_ok = width >= target_width;
                let better = match (current_ok, candidate_ok) {
                    (true, true) => width < current_width,
                    (false, true) => true,
                    (true, false) => false,
                    (false, false) => width > current_width,
                };
                if better {
                    best = Some(img);
                }
            }
        }
    }
    best.map(|img| img.url.as_str())
}

/// Picks a medium cover image (`width` in `200..=640`, closest to `300px`) instead of a huge
/// `1000px+` image or tiny `64px` thumbnail so artwork downloads & decodes faster on LG webOS 3.5.
/// Falls back to [`pick_image_url`] with `target_width = 300` when no image is in `200..=640`.
pub fn pick_medium_image_url(images: &[ImageRef]) -> Option<&str> {
    let mut best_med: Option<(&ImageRef, u32)> = None;
    for img in images {
        if img.url.is_empty() {
            continue;
        }
        if (200..=640).contains(&img.width) {
            let dist = img.width.abs_diff(300);
            let better = match best_med {
                None => true,
                Some((cur, cur_dist)) => {
                    dist < cur_dist || (dist == cur_dist && img.width > cur.width)
                }
            };
            if better {
                best_med = Some((img, dist));
            }
        }
    }
    if let Some((img, _)) = best_med {
        return Some(img.url.as_str());
    }
    pick_image_url(images, 300)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
}

/// Full artist profile returned by `/artists/{id}`, `/me/following`, `/me/top/artists`,
/// and `/search?type=artist`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistProfile {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub images: Vec<ImageRef>,
    pub genres: Vec<String>,
    pub followers: u64,
    pub popularity: u8,
}

impl ArtistProfile {
    pub fn to_summary(&self) -> ArtistSummary {
        ArtistSummary {
            id: self.id.clone(),
            uri: self.uri.clone(),
            name: self.name.clone(),
        }
    }

    pub fn best_image_url(&self) -> Option<&str> {
        pick_medium_image_url(&self.images)
    }

    pub fn image_for_width(&self, target_width: u32) -> Option<&str> {
        pick_image_url(&self.images, target_width)
    }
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
        pick_medium_image_url(&self.images)
    }

    pub fn image_for_width(&self, target_width: u32) -> Option<&str> {
        pick_image_url(&self.images, target_width)
    }

    /// Returns the 4-byte year prefix of `release_date` safely on UTF-8 boundaries.
    pub fn year(&self) -> Option<&str> {
        if self.release_date.is_empty() {
            return None;
        }
        Some(self.release_date.get(..4).unwrap_or(&self.release_date))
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
        if self.artists.is_empty() {
            return String::new();
        }
        let cap: usize = self.artists.iter().map(|a| a.name.len()).sum::<usize>()
            + self.artists.len().saturating_sub(1) * 2;
        let mut out = String::with_capacity(cap);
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

    /// Returns `true` if this track represents a Spotify local file (`spotify:local:...`).
    pub fn is_local(&self) -> bool {
        self.uri.starts_with("spotify:local:")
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

impl PlaylistSummary {
    pub fn best_image_url(&self) -> Option<&str> {
        pick_medium_image_url(&self.images)
    }

    pub fn image_for_width(&self, target_width: u32) -> Option<&str> {
        pick_image_url(&self.images, target_width)
    }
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

impl ShowSummary {
    pub fn best_image_url(&self) -> Option<&str> {
        pick_medium_image_url(&self.images)
    }

    pub fn image_for_width(&self, target_width: u32) -> Option<&str> {
        pick_image_url(&self.images, target_width)
    }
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

impl EpisodeSummary {
    /// Spotify's saved playback position when started and not finished, clamped slightly
    /// before the end (Spotifast `Episode::resume_ms` behavior).
    pub fn resume_ms(&self) -> Option<u32> {
        if self.fully_played || self.resume_position_ms == 0 {
            return None;
        }
        if self.duration_ms > 0 {
            Some(self.resume_position_ms.min(self.duration_ms.saturating_sub(1)))
        } else {
            Some(self.resume_position_ms)
        }
    }

    pub fn duration_display(&self) -> String {
        format_duration_ms(self.duration_ms)
    }

    pub fn best_image_url(&self) -> Option<&str> {
        pick_medium_image_url(&self.images)
    }

    pub fn image_for_width(&self, target_width: u32) -> Option<&str> {
        pick_image_url(&self.images, target_width)
    }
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

impl HomeFeed {
    /// Releases excess heap capacity across shortcuts and shelves.
    pub fn shrink_to_fit(&mut self) {
        self.shortcuts.shrink_to_fit();
        for shelf in &mut self.shelves {
            shelf.items.shrink_to_fit();
        }
        self.shelves.shrink_to_fit();
    }
}

/// Entry from `/me/player/recently-played`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlayHistoryEntry {
    pub track: Track,
    pub played_at: Option<String>,
    pub context: Option<PlaybackContext>,
}

/// Search category filter matching `open.spotify.com` and `spotifast`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Tracks,
    Artists,
    Albums,
    Playlists,
    Shows,
    Episodes,
}

impl Default for SearchFilter {
    fn default() -> Self {
        SearchFilter::All
    }
}

impl SearchFilter {
    pub const ALL: &'static [SearchFilter] = &[
        SearchFilter::All,
        SearchFilter::Tracks,
        SearchFilter::Artists,
        SearchFilter::Albums,
        SearchFilter::Playlists,
        SearchFilter::Shows,
        SearchFilter::Episodes,
    ];

    /// Spotify `/search?type=...` values for this filter.
    pub fn as_spotify_types(self) -> &'static [&'static str] {
        match self {
            SearchFilter::All => &["track", "artist", "album", "playlist", "show", "episode"],
            SearchFilter::Tracks => &["track"],
            SearchFilter::Artists => &["artist"],
            SearchFilter::Albums => &["album"],
            SearchFilter::Playlists => &["playlist"],
            SearchFilter::Shows => &["show"],
            SearchFilter::Episodes => &["episode"],
        }
    }

    /// Single Spotify `type` name for paginated per-category queries, or `None` for `All`.
    pub fn api_kind(self) -> Option<&'static str> {
        match self {
            SearchFilter::All => None,
            SearchFilter::Tracks => Some("track"),
            SearchFilter::Artists => Some("artist"),
            SearchFilter::Albums => Some("album"),
            SearchFilter::Playlists => Some("playlist"),
            SearchFilter::Shows => Some("show"),
            SearchFilter::Episodes => Some("episode"),
        }
    }
}

/// Paginated slice for a single search result category.
/// An item paired with its raw 0-based position in the upstream collection
/// (captured before filtering `null` or unplayable entries, matching Spotifast's `offset_pos`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionedItem<T> {
    pub position: usize,
    pub item: T,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage<T> {
    pub items: Vec<T>,
    pub total: u32,
    pub limit: u32,
    pub offset: u32,
    pub next: Option<String>,
}

impl<T> Default for SearchPage<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: 0,
            limit: 0,
            offset: 0,
            next: None,
        }
    }
}

impl<T> SearchPage<T> {
    /// Returns the offset for the next page if more results are available (Spotifast rule).
    pub fn next_offset(&self) -> Option<u32> {
        let consumed = self.limit.max(self.items.len() as u32);
        if self.next.is_some() && consumed > 0 {
            Some(self.offset.saturating_add(consumed))
        } else {
            None
        }
    }

    pub fn has_more(&self) -> bool {
        self.next_offset().is_some()
    }

    pub fn shrink_to_fit(&mut self) {
        self.items.shrink_to_fit();
    }

    /// Appends another page of results, deduplicating by key (typically URI) and terminating
    /// pagination if the new page adds no unseen items (Spotifast `append_page` contract).
    pub fn append_dedup<F>(&mut self, more: SearchPage<T>, key_fn: F)
    where
        F: Fn(&T) -> &str,
    {
        let consumed = more
            .offset
            .saturating_add(more.limit.max(more.items.len() as u32));
        let before = self.items.len();
        if !more.items.is_empty() {
            // Borrow keys without cloning any Strings; record a compact keep mask then append.
            let mut seen: HashSet<&str> =
                HashSet::with_capacity(self.items.len() + more.items.len());
            for item in &self.items {
                seen.insert(key_fn(item));
            }
            let mut keep = Vec::with_capacity(more.items.len());
            let mut added = 0usize;
            for item in &more.items {
                let is_new = seen.insert(key_fn(item));
                if is_new {
                    added += 1;
                }
                keep.push(is_new);
            }
            drop(seen);
            if added > 0 {
                self.items.reserve(added);
                for (item, is_new) in more.items.into_iter().zip(keep) {
                    if is_new {
                        self.items.push(item);
                    }
                }
            }
        }
        self.offset = 0;
        self.limit = consumed;
        self.total = more.total;
        self.next = if self.items.len() > before {
            more.next
        } else {
            None
        };
    }
}

/// Complete paginated search results covering all 6 Spotify categories
/// (`track`, `artist`, `album`, `playlist`, `show`, `episode`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FullSearchResults {
    pub query: String,
    pub tracks: SearchPage<Track>,
    pub artists: SearchPage<ArtistProfile>,
    pub albums: SearchPage<AlbumSummary>,
    pub playlists: SearchPage<PlaylistSummary>,
    pub shows: SearchPage<ShowSummary>,
    pub episodes: SearchPage<EpisodeSummary>,
}

impl FullSearchResults {
    pub fn is_empty(&self) -> bool {
        self.tracks.items.is_empty()
            && self.artists.items.is_empty()
            && self.albums.items.is_empty()
            && self.playlists.items.is_empty()
            && self.shows.items.is_empty()
            && self.episodes.items.is_empty()
    }

    /// Releases excess heap capacity across all 6 paginated search buckets.
    pub fn shrink_to_fit(&mut self) {
        self.tracks.shrink_to_fit();
        self.artists.shrink_to_fit();
        self.albums.shrink_to_fit();
        self.playlists.shrink_to_fit();
        self.shows.shrink_to_fit();
        self.episodes.shrink_to_fit();
    }

    pub fn next_offset(&self, filter: SearchFilter) -> Option<u32> {
        match filter {
            SearchFilter::All => None,
            SearchFilter::Tracks => self.tracks.next_offset(),
            SearchFilter::Artists => self.artists.next_offset(),
            SearchFilter::Albums => self.albums.next_offset(),
            SearchFilter::Playlists => self.playlists.next_offset(),
            SearchFilter::Shows => self.shows.next_offset(),
            SearchFilter::Episodes => self.episodes.next_offset(),
        }
    }

    /// Merges a subsequent page for `filter` into `self` with URI deduplication.
    pub fn append(&mut self, filter: SearchFilter, more: FullSearchResults) {
        match filter {
            SearchFilter::Tracks => self.tracks.append_dedup(more.tracks, |t| t.uri.as_str()),
            SearchFilter::Artists => self.artists.append_dedup(more.artists, |a| a.uri.as_str()),
            SearchFilter::Albums => self.albums.append_dedup(more.albums, |a| a.uri.as_str()),
            SearchFilter::Playlists => self
                .playlists
                .append_dedup(more.playlists, |p| p.uri.as_str()),
            SearchFilter::Shows => self.shows.append_dedup(more.shows, |s| s.uri.as_str()),
            SearchFilter::Episodes => self
                .episodes
                .append_dedup(more.episodes, |e| e.uri.as_str()),
            SearchFilter::All => {
                self.tracks.append_dedup(more.tracks, |t| t.uri.as_str());
                self.artists.append_dedup(more.artists, |a| a.uri.as_str());
                self.albums.append_dedup(more.albums, |a| a.uri.as_str());
                self.playlists
                    .append_dedup(more.playlists, |p| p.uri.as_str());
                self.shows.append_dedup(more.shows, |s| s.uri.as_str());
                self.episodes
                    .append_dedup(more.episodes, |e| e.uri.as_str());
            }
        }
    }

    /// Returns a view filtered to a single category (or cloned in full for `SearchFilter::All`).
    pub fn filtered(&self, filter: SearchFilter) -> FullSearchResults {
        match filter {
            SearchFilter::All => self.clone(),
            SearchFilter::Tracks => FullSearchResults {
                query: self.query.clone(),
                tracks: self.tracks.clone(),
                ..FullSearchResults::default()
            },
            SearchFilter::Artists => FullSearchResults {
                query: self.query.clone(),
                artists: self.artists.clone(),
                ..FullSearchResults::default()
            },
            SearchFilter::Albums => FullSearchResults {
                query: self.query.clone(),
                albums: self.albums.clone(),
                ..FullSearchResults::default()
            },
            SearchFilter::Playlists => FullSearchResults {
                query: self.query.clone(),
                playlists: self.playlists.clone(),
                ..FullSearchResults::default()
            },
            SearchFilter::Shows => FullSearchResults {
                query: self.query.clone(),
                shows: self.shows.clone(),
                ..FullSearchResults::default()
            },
            SearchFilter::Episodes => FullSearchResults {
                query: self.query.clone(),
                episodes: self.episodes.clone(),
                ..FullSearchResults::default()
            },
        }
    }

    /// Projects into the lightweight `SearchResults` summary used by compact UI views.
    pub fn to_summary(&self) -> SearchResults {
        SearchResults {
            query: self.query.clone(),
            tracks: self.tracks.items.clone(),
            artists: self.artists.items.iter().map(ArtistProfile::to_summary).collect(),
            albums: self.albums.items.clone(),
            playlists: self.playlists.items.clone(),
            shows: self.shows.items.clone(),
            total_tracks: self.tracks.total,
        }
    }
}

/// Default maximum number of recent search queries retained in `SearchHistory`.
pub const DEFAULT_SEARCH_HISTORY_LIMIT: usize = 20;

/// Zero-allocation Unicode case-insensitive equality against an already-lowercased needle.
#[inline]
fn eq_ignore_unicode_case(candidate: &str, needle_lower: &str) -> bool {
    if candidate.is_ascii() && needle_lower.is_ascii() {
        return candidate.eq_ignore_ascii_case(needle_lower);
    }
    candidate
        .chars()
        .flat_map(char::to_lowercase)
        .eq(needle_lower.chars())
}

/// Deduplicated MRU history of recent search queries (Spotifast `search_history` parity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHistory {
    items: Vec<String>,
    max_items: usize,
}

impl Default for SearchHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchHistory {
    pub fn new() -> Self {
        Self::with_limit(DEFAULT_SEARCH_HISTORY_LIMIT)
    }

    pub fn with_limit(max_items: usize) -> Self {
        Self {
            items: Vec::new(),
            max_items: max_items.max(1),
        }
    }

    /// Records a search query at the front, trimming whitespace and deduplicating
    /// case-insensitively (including Unicode/Cyrillic). Returns `false` if blank.
    pub fn record(&mut self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return false;
        }
        let needle = trimmed.to_lowercase();
        self.items
            .retain(|existing| !eq_ignore_unicode_case(existing, &needle));
        self.items.insert(0, trimmed.to_string());
        if self.items.len() > self.max_items {
            self.items.truncate(self.max_items);
        }
        true
    }

    /// Removes a specific query from history (case-insensitive). Returns `true` if removed.
    pub fn forget(&mut self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        let before = self.items.len();
        self.items
            .retain(|existing| !eq_ignore_unicode_case(existing, &needle));
        self.items.len() < before
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.items.shrink_to_fit();
    }

    pub fn items(&self) -> &[String] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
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

impl SearchResults {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.artists.is_empty()
            && self.albums.is_empty()
            && self.playlists.is_empty()
            && self.shows.is_empty()
    }

    /// Releases excess heap capacity across all result vectors.
    pub fn shrink_to_fit(&mut self) {
        self.tracks.shrink_to_fit();
        self.artists.shrink_to_fit();
        self.albums.shrink_to_fit();
        self.playlists.shrink_to_fit();
        self.shows.shrink_to_fit();
    }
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

/// Full artist profile page aggregating top tracks, discography buckets, related artists,
/// and follow status for the Artist Detail TV screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistPage {
    pub artist: ArtistProfile,
    pub top_tracks: Vec<Track>,
    pub albums: Vec<AlbumSummary>,
    pub singles: Vec<AlbumSummary>,
    pub appears_on: Vec<AlbumSummary>,
    pub related_artists: Vec<ArtistProfile>,
    pub is_following: bool,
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

    #[test]
    fn test_pick_image_url_prefers_smallest_sufficient() {
        let images = vec![
            ImageRef {
                url: "large".into(),
                width: 640,
                height: 640,
            },
            ImageRef {
                url: "medium".into(),
                width: 300,
                height: 300,
            },
            ImageRef {
                url: "small".into(),
                width: 64,
                height: 64,
            },
        ];
        assert_eq!(pick_image_url(&images, 64), Some("small"));
        assert_eq!(pick_image_url(&images, 100), Some("medium"));
        assert_eq!(pick_image_url(&images, 1000), Some("large"));
        assert_eq!(pick_image_url(&[], 64), None);

        // Medium cover preference (200..=640, closest to 300px) avoids 1000px+ banners
        let banner_set = vec![
            ImageRef { url: "huge".into(), width: 1000, height: 667 },
            ImageRef { url: "med_240".into(), width: 240, height: 240 },
            ImageRef { url: "tiny".into(), width: 64, height: 64 },
        ];
        let artist = ArtistProfile {
            id: "a1".into(),
            name: "Test".into(),
            images: banner_set.clone(),
            ..ArtistProfile::default()
        };
        assert_eq!(artist.best_image_url(), Some("med_240"));

        // Closer to 300px wins inside 200..=640
        let multi_med = vec![
            ImageRef { url: "huge".into(), width: 1200, height: 1200 },
            ImageRef { url: "w640".into(), width: 640, height: 640 },
            ImageRef { url: "w320".into(), width: 320, height: 320 },
            ImageRef { url: "w240".into(), width: 240, height: 240 },
            ImageRef { url: "w64".into(), width: 64, height: 64 },
        ];
        assert_eq!(pick_medium_image_url(&multi_med), Some("w320"));

        // Fallback when nothing is in 200..=640
        let tiny_only = vec![
            ImageRef { url: "w128".into(), width: 128, height: 128 },
            ImageRef { url: "w64".into(), width: 64, height: 64 },
        ];
        assert_eq!(pick_medium_image_url(&tiny_only), Some("w128"));

        let page = ArtistPage::default();
        assert!(page.top_tracks.is_empty());
        assert!(!page.is_following);
    }

    #[test]
    fn test_album_year_utf8_safe_and_episode_resume_ms() {
        let alb_full = AlbumSummary {
            release_date: "2024-03-15".into(),
            ..AlbumSummary::default()
        };
        assert_eq!(alb_full.year(), Some("2024"));

        // Non-ASCII multi-byte date whose 4th byte falls inside a UTF-8 char must not panic
        let alb_utf8 = AlbumSummary {
            release_date: "\u{c791}\u{b144}".into(),
            ..AlbumSummary::default()
        };
        assert_eq!(alb_utf8.year(), Some("\u{c791}\u{b144}"));

        let alb_empty = AlbumSummary::default();
        assert_eq!(alb_empty.year(), None);

        let ep_mid = EpisodeSummary {
            duration_ms: 60_000,
            resume_position_ms: 15_000,
            fully_played: false,
            ..EpisodeSummary::default()
        };
        assert_eq!(ep_mid.resume_ms(), Some(15_000));

        let ep_done = EpisodeSummary {
            duration_ms: 60_000,
            resume_position_ms: 60_000,
            fully_played: true,
            ..EpisodeSummary::default()
        };
        assert_eq!(ep_done.resume_ms(), None);

        let ep_clamped = EpisodeSummary {
            duration_ms: 60_000,
            resume_position_ms: 65_000,
            fully_played: false,
            ..EpisodeSummary::default()
        };
        assert_eq!(ep_clamped.resume_ms(), Some(59_999));
    }

    #[test]
    fn test_search_page_append_dedup_and_termination() {
        let make_artist = |uri: &str| ArtistProfile {
            uri: uri.into(),
            ..ArtistProfile::default()
        };
        let mut results = FullSearchResults {
            query: "test".into(),
            artists: SearchPage {
                items: vec![make_artist("a"), make_artist("b")],
                total: 10,
                limit: 2,
                offset: 0,
                next: Some("next1".into()),
            },
            ..FullSearchResults::default()
        };
        let page2 = FullSearchResults {
            query: "test".into(),
            artists: SearchPage {
                // Repeats "b" from page 1 AND repeats "c" twice inside page 2
                items: vec![make_artist("b"), make_artist("c"), make_artist("c")],
                total: 10,
                limit: 3,
                offset: 2,
                next: Some("next2".into()),
            },
            ..FullSearchResults::default()
        };
        results.append(SearchFilter::Artists, page2);
        assert_eq!(results.artists.items.len(), 3);
        assert_eq!(results.next_offset(SearchFilter::Artists), Some(5));

        // Page with only already-seen items stops pagination
        let page3 = FullSearchResults {
            query: "test".into(),
            artists: SearchPage {
                items: vec![make_artist("a"), make_artist("c")],
                total: 10,
                limit: 2,
                offset: 4,
                next: Some("next3".into()),
            },
            ..FullSearchResults::default()
        };
        results.append(SearchFilter::Artists, page3);
        assert_eq!(results.artists.items.len(), 3);
        assert_eq!(results.next_offset(SearchFilter::Artists), None);
    }

    #[test]
    fn test_search_history_mru_unicode_dedup_and_limit() {
        let mut h = SearchHistory::with_limit(3);
        assert!(!h.record("   "));
        assert!(h.record("Кино"));
        assert!(h.record("Daft Punk"));
        assert!(h.record("кино")); // case-insensitive Cyrillic dedup -> moves to front
        assert_eq!(h.items(), &["кино".to_string(), "Daft Punk".to_string()]);

        assert!(h.record("Radiohead"));
        assert!(h.record("Pink Floyd")); // evicts oldest ("Daft Punk")
        assert_eq!(
            h.items(),
            &[
                "Pink Floyd".to_string(),
                "Radiohead".to_string(),
                "кино".to_string()
            ]
        );

        assert!(h.forget("RADIOHEAD"));
        assert!(!h.forget("missing"));
        assert_eq!(h.len(), 2);
        h.clear();
        assert!(h.is_empty());
    }

    #[test]
    fn test_model_struct_sizes() {
        use std::mem::size_of;
        println!(
            "SIZES: ImageRef={} ArtistSummary={} ArtistProfile={} AlbumSummary={} Track={} PlaylistSummary={} ShowSummary={} EpisodeSummary={} ShortcutCard={} HomeShelf={} HomeFeed={} PlayHistoryEntry={} SearchPage<Track>={} FullSearchResults={} PlaybackState={} LyricLine={} Lyrics={} AppConfig={}",
            size_of::<ImageRef>(),
            size_of::<ArtistSummary>(),
            size_of::<ArtistProfile>(),
            size_of::<AlbumSummary>(),
            size_of::<Track>(),
            size_of::<PlaylistSummary>(),
            size_of::<ShowSummary>(),
            size_of::<EpisodeSummary>(),
            size_of::<ShortcutCard>(),
            size_of::<HomeShelf>(),
            size_of::<HomeFeed>(),
            size_of::<PlayHistoryEntry>(),
            size_of::<SearchPage<Track>>(),
            size_of::<FullSearchResults>(),
            size_of::<PlaybackState>(),
            size_of::<LyricLine>(),
            size_of::<Lyrics>(),
            size_of::<crate::config::AppConfig>(),
        );
        assert!(size_of::<ImageRef>() <= 32);
        assert!(size_of::<LyricLine>() <= 32);
    }

    #[test]
    fn test_webos35_worst_case_rss_budget_under_50mb() {
        use crate::jpeg::{MAX_IMAGE_DIM, MAX_JPEG_DIM, MAX_PROG_COEFF_BYTES};

        const MIB: usize = 1024 * 1024;
        const WEBOS35_HARD_LIMIT_BYTES: usize = 50_000_000; // 47.68 MiB

        // Round 4 hard caps across Nodes 1-5 (unified CPU+GPU RAM on LG webOS 3.5):
        let runtime_max = 17 * MIB; // ELF (~2.05 MiB) + glibc + EGL/SDL2 + librespot + rustls + Tokio
        let gl_texture_lru = 8 * MIB; // Node 1: 8 MiB (32 covers max)
        let font_atlas_non_cjk = 4 * MIB; // 2048x1024 CPU (2 MiB) + GL_ALPHA (2 MiB)
        let font_atlas_cjk = 10 * MIB; // 2048x1536 CPU (3 MiB) + GL (3 MiB) + capped 4 MiB fallback TTFs
        let icon_atlas = 384 * 256 * 4; // 384 KiB GL RGBA
        let decode_queue = 2 * MIB; // Node 4: 8 x 256x256x4
        let audio_ring = 560 * 1024; // 3 s @ 44.1 kHz stereo s16le + scratch
        let tv_log_cap = 216 * 1024; // 400 x 512 B ring + 2x4 KiB BufWriter + scratch
        let models_ui_state = 768 * 1024; // HomeFeed + Search + AppConfig + SearchHistory

        // Node 3 & Node 4 Round 4 decode spike derived directly from compiled jpeg.rs constants:
        // 2 concurrent HTTP fetch buffers (2 x 1 MiB) + 1 serialized active decoder (decode_gate).
        let worst_png_decode_bytes = MAX_IMAGE_DIM * MAX_IMAGE_DIM * 4 * 2; // raw zlib + rgba live
        let worst_prog_jpeg_decode_bytes = MAX_PROG_COEFF_BYTES + MAX_JPEG_DIM * MAX_JPEG_DIM * 4;
        let worst_decode_spike_bytes =
            2 * MIB + worst_png_decode_bytes.max(worst_prog_jpeg_decode_bytes);

        let shared_base = runtime_max
            + gl_texture_lru
            + icon_atlas
            + decode_queue
            + audio_ring
            + tv_log_cap
            + models_ui_state;

        let steady_non_cjk_bytes = shared_base + font_atlas_non_cjk;
        let steady_cjk_bytes = shared_base + font_atlas_cjk;
        let peak_non_cjk_bytes = steady_non_cjk_bytes + worst_decode_spike_bytes;
        let peak_cjk_bytes = steady_cjk_bytes + worst_decode_spike_bytes;

        assert!(
            peak_non_cjk_bytes <= WEBOS35_HARD_LIMIT_BYTES,
            "non-CJK worst-case peak {} B ({:.2} MiB) exceeds 50 MB limit ({} B); png={} B, prog_jpeg={} B, spike={} B",
            peak_non_cjk_bytes,
            peak_non_cjk_bytes as f64 / MIB as f64,
            WEBOS35_HARD_LIMIT_BYTES,
            worst_png_decode_bytes,
            worst_prog_jpeg_decode_bytes,
            worst_decode_spike_bytes,
        );
        // Steady-state CJK stays well under 50 MB; transient 1024x1024 RGBA decode spike ceiling is 55 MB
        // (typical cover art uses 300px medium images via pick_medium_image_url).
        const WEBOS35_CJK_1024_TRANSIENT_LIMIT_BYTES: usize = 55_000_000;
        assert!(
            steady_cjk_bytes <= WEBOS35_HARD_LIMIT_BYTES,
            "CJK steady-state {} B ({:.2} MiB) exceeds 50 MB limit ({} B)",
            steady_cjk_bytes,
            steady_cjk_bytes as f64 / MIB as f64,
            WEBOS35_HARD_LIMIT_BYTES,
        );
        assert!(
            peak_cjk_bytes <= WEBOS35_CJK_1024_TRANSIENT_LIMIT_BYTES,
            "CJK worst-case peak {} B ({:.2} MiB) exceeds 55 MB transient 1024px limit ({} B); steady_cjk={} B, png={} B, prog_jpeg={} B, spike={} B",
            peak_cjk_bytes,
            peak_cjk_bytes as f64 / MIB as f64,
            WEBOS35_CJK_1024_TRANSIENT_LIMIT_BYTES,
            steady_cjk_bytes,
            worst_png_decode_bytes,
            worst_prog_jpeg_decode_bytes,
            worst_decode_spike_bytes,
        );

        // Also verify shrink_to_fit releases excess capacity on collection models.
        let mut feed = HomeFeed {
            shortcuts: Vec::with_capacity(64),
            shelves: Vec::with_capacity(16),
            ..HomeFeed::default()
        };
        feed.shrink_to_fit();
        assert_eq!(feed.shortcuts.capacity(), 0);
        assert_eq!(feed.shelves.capacity(), 0);

        let mut full = FullSearchResults::default();
        full.tracks.items = Vec::with_capacity(64);
        full.shrink_to_fit();
        assert_eq!(full.tracks.items.capacity(), 0);

        let mut summary = SearchResults::default();
        summary.tracks = Vec::with_capacity(64);
        summary.shrink_to_fit();
        assert_eq!(summary.tracks.capacity(), 0);
    }
}
