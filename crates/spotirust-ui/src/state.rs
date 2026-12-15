//! SpotiRust TV — Clean-slate 10-foot TV UI state machine & unbreakable 4-way D-pad navigation.

use spotirust_api::SearchGeneration;
use spotirust_core::i18n::Lang;
use spotirust_core::models::{
    AlbumSummary, ArtistPage, ArtistProfile, ArtistSummary, ConnectDevice, ContentKind, HomeFeed,
    HomeShelf, ImageRef, JamGuest, JamSession, LyricLine, Lyrics, PlaybackState, PlaylistSummary,
    RadioStation, RepeatMode, SearchResults, ShortcutCard, ShowSummary, Track, UserProfile,
};
use spotirust_webos::{PlatformEvent, RemoteKey, LOGICAL_HEIGHT};

/// Shared scrolling layout constants (single source of truth for `state.rs` & `render.rs`).
pub const COLLECTION_LIST_TOP: f32 = 226.0;
pub const TRACK_ROW_H: f32 = 54.0;
pub const TRACK_ROW_STRIDE: f32 = 56.0;
pub const QUEUE_LIST_TOP: f32 = 236.0;
pub const LIKED_LIST_TOP: f32 = 172.0;
pub const LIB_GRID_TOP: f32 = 148.0;
pub const LIB_GRID_CARD_H: f32 = 262.0;
pub const LIB_GRID_ROW_STEP: f32 = 282.0;
pub const SEARCH_LIST_TOP: f32 = 144.0;
pub const SEARCH_ROW_H: f32 = 56.0;
pub const SEARCH_ROW_STRIDE: f32 = 58.0;
pub const RADIO_LIST_TOP: f32 = 210.0;
pub const LYRICS_LIST_TOP: f32 = 108.0;
pub const LYRICS_ROW_STRIDE: f32 = 64.0;
pub const ARTIST_BODY_TOP: f32 = 208.0;
pub const ARTIST_CARD_H: f32 = 248.0;
pub const ARTIST_CARD_ROW_STEP: f32 = 266.0;
pub const ARTIST_RELATED_H: f32 = 216.0;

#[inline]
fn scroll_item_into_view(target_scroll_y: &mut f32, y: f32, item_h: f32, visible_h: f32) {
    let vis = visible_h.max(item_h);
    if y < *target_scroll_y {
        *target_scroll_y = y.max(0.0);
    } else if y + item_h > *target_scroll_y + vis {
        *target_scroll_y = (y + item_h - vis).max(0.0);
    }
}

/// Zero-allocation ASCII case-insensitive substring check (`needle` must be lowercase ASCII).
#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle_lower: &[u8]) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if h.len() < n {
        return false;
    }
    h.windows(n)
        .any(|w| w.iter().zip(needle_lower).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

/// All screens in SpotiRust TV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenId {
    Home,
    CollectionDetail,
    NowPlaying,
    Lyrics,
    Queue,
    Library,
    Search,
    Devices,
    Login,
    Radio,
    Jam,
    ArtistDetail,
}

impl ScreenId {
    pub const ALL: [ScreenId; 12] = [
        ScreenId::Home,
        ScreenId::CollectionDetail,
        ScreenId::NowPlaying,
        ScreenId::Lyrics,
        ScreenId::Queue,
        ScreenId::Library,
        ScreenId::Search,
        ScreenId::Devices,
        ScreenId::Login,
        ScreenId::Radio,
        ScreenId::Jam,
        ScreenId::ArtistDetail,
    ];

    pub fn filename(self) -> &'static str {
        match self {
            ScreenId::Home => "01_home.png",
            ScreenId::CollectionDetail => "02_collection_detail.png",
            ScreenId::NowPlaying => "03_now_playing.png",
            ScreenId::Lyrics => "04_lyrics.png",
            ScreenId::Queue => "05_queue.png",
            ScreenId::Library => "06_library.png",
            ScreenId::Search => "07_search.png",
            ScreenId::Devices => "08_devices.png",
            ScreenId::Login => "09_login.png",
            ScreenId::Radio => "10_radio.png",
            ScreenId::Jam => "11_jam.png",
            ScreenId::ArtistDetail => "12_artist_detail.png",
        }
    }

    pub fn has_left_rail(self) -> bool {
        !matches!(self, ScreenId::NowPlaying | ScreenId::Lyrics | ScreenId::Login)
    }

    pub fn rail_index(self) -> Option<usize> {
        match self {
            ScreenId::Home => Some(0),
            ScreenId::Search => Some(1),
            ScreenId::Library | ScreenId::CollectionDetail => Some(2),
            ScreenId::NowPlaying | ScreenId::Lyrics | ScreenId::Queue => Some(3),
            ScreenId::Devices | ScreenId::Jam => Some(4),
            ScreenId::Radio | ScreenId::Login | ScreenId::ArtistDetail => None,
        }
    }
}

/// 5 clean items in the collapsible Left Navigation Rail.
pub const RAIL_SCREENS: [ScreenId; 5] = [
    ScreenId::Home,
    ScreenId::Search,
    ScreenId::Library,
    ScreenId::NowPlaying,
    ScreenId::Devices,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryTab {
    Playlists,
    LikedSongs,
    Albums,
    Artists,
    Podcasts,
}

impl LibraryTab {
    pub const ALL: [LibraryTab; 5] = [
        LibraryTab::Playlists,
        LibraryTab::LikedSongs,
        LibraryTab::Albums,
        LibraryTab::Artists,
        LibraryTab::Podcasts,
    ];

    pub fn index(self) -> usize {
        match self {
            LibraryTab::Playlists => 0,
            LibraryTab::LikedSongs => 1,
            LibraryTab::Albums => 2,
            LibraryTab::Artists => 3,
            LibraryTab::Podcasts => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Tracks,
    Playlists,
    Albums,
    Artists,
}

impl SearchFilter {
    pub const ALL: [SearchFilter; 5] = [
        SearchFilter::All,
        SearchFilter::Tracks,
        SearchFilter::Playlists,
        SearchFilter::Albums,
        SearchFilter::Artists,
    ];

    pub fn index(self) -> usize {
        match self {
            SearchFilter::All => 0,
            SearchFilter::Tracks => 1,
            SearchFilter::Playlists => 2,
            SearchFilter::Albums => 3,
            SearchFilter::Artists => 4,
        }
    }
}

/// Compact TV keyboard layouts (rows 0..=3 letters, row 4 digits 0..9, row 5 actions).
pub const KB_ROWS_EN: [&[&str]; 4] = [
    &["A", "B", "C", "D", "E", "F", "G"],
    &["H", "I", "J", "K", "L", "M", "N"],
    &["O", "P", "Q", "R", "S", "T", "U"],
    &["V", "W", "X", "Y", "Z"],
];

pub const KB_ROWS_RU: [&[&str]; 4] = [
    &["А", "Б", "В", "Г", "Д", "Е", "Ж"],
    &["З", "И", "Й", "К", "Л", "М", "Н"],
    &["О", "П", "Р", "С", "Т", "У", "Ф"],
    &["Х", "Ц", "Ч", "Ш", "Я"],
];

pub const KB_DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// State for `ScreenId::CollectionDetail` (opened when selecting any Playlist or Album).
#[derive(Debug, Clone, Default)]
pub struct CollectionDetailState {
    pub uri: String,
    pub title: String,
    pub subtitle: String,
    pub image_url: String,
    pub kind: ContentKind,
    pub tracks: Vec<Track>,
    pub loading: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtistDiscographyFilter {
    #[default]
    All,
    Albums,
    Singles,
    AppearsOn,
}

impl ArtistDiscographyFilter {
    pub const ALL: [ArtistDiscographyFilter; 4] = [
        ArtistDiscographyFilter::All,
        ArtistDiscographyFilter::Albums,
        ArtistDiscographyFilter::Singles,
        ArtistDiscographyFilter::AppearsOn,
    ];

    pub fn index(self) -> usize {
        match self {
            ArtistDiscographyFilter::All => 0,
            ArtistDiscographyFilter::Albums => 1,
            ArtistDiscographyFilter::Singles => 2,
            ArtistDiscographyFilter::AppearsOn => 3,
        }
    }
}

/// State for `ScreenId::ArtistDetail` (opened when selecting any Artist).
#[derive(Debug, Clone, Default)]
pub struct ArtistDetailState {
    pub artist_id: String,
    pub page: ArtistPage,
    pub loading: bool,
    pub discography_filter: ArtistDiscographyFilter,
}

/// Individual row item inside the Long-Press OK Track Context Menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackMenuItem {
    PlayNext,
    AddToQueue,
    ToggleLike,
    AddToPlaylist,
    RemoveFromPlaylist,
    TrackRadio,
    GoToArtist,
    GoToAlbum,
    Cancel,
}

/// Modal context menu state opened via long-press OK (>= 450 ms) or Yellow on a focused track.
#[derive(Debug, Clone)]
pub struct TrackContextMenuState {
    pub track: Track,
    pub source_playlist_id: Option<String>,
    pub is_liked: bool,
    pub selected_idx: usize,
    pub picking_playlist: bool,
    pub playlist_idx: usize,
    pub return_focus: FocusZone,
}

impl TrackContextMenuState {
    /// Zero-allocation list of visible menu items for this track context menu.
    pub fn items(&self) -> ([TrackMenuItem; 9], usize) {
        let mut out = [TrackMenuItem::Cancel; 9];
        let mut n = 0usize;
        out[n] = TrackMenuItem::PlayNext;
        n += 1;
        out[n] = TrackMenuItem::AddToQueue;
        n += 1;
        out[n] = TrackMenuItem::ToggleLike;
        n += 1;
        out[n] = TrackMenuItem::AddToPlaylist;
        n += 1;
        if self.source_playlist_id.is_some() {
            out[n] = TrackMenuItem::RemoveFromPlaylist;
            n += 1;
        }
        out[n] = TrackMenuItem::TrackRadio;
        n += 1;
        if !self.track.artists.is_empty() {
            out[n] = TrackMenuItem::GoToArtist;
            n += 1;
        }
        if !self.track.album.id.is_empty() || !self.track.album.uri.is_empty() {
            out[n] = TrackMenuItem::GoToAlbum;
            n += 1;
        }
        out[n] = TrackMenuItem::Cancel;
        n += 1;
        (out, n)
    }
}

/// Explicit, type-safe focus targets across all screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusZone {
    /// Collapsible Left Navigation Rail (`0..5`).
    Rail(usize),
    /// Official Spotify TV top-right Now-Playing pill (opens full-screen `NowPlaying` on Enter).
    TopNowPlaying,
    /// Home 2×4 Quick-Access Shortcut tile (`0..8`, 4 cols × 2 rows).
    HomeShortcut(usize),
    /// Home shelf card `(shelf_idx, card_idx)`.
    HomeShelf(usize, usize),
    /// CollectionDetail action buttons: `0 = Play All`, `1 = Shuffle`.
    CollectionAction(usize),
    /// CollectionDetail numbered track row.
    CollectionTrack(usize),
    /// NowPlaying interactive timeline / scrub bar (Left/Right seeks ±10s).
    NowPlayingScrub,
    /// NowPlaying 5 large circular transport controls:
    /// `0 = Shuffle`, `1 = Prev`, `2 = Play/Pause`, `3 = Next`, `4 = Repeat`.
    NowPlayingTransport(usize),
    /// NowPlaying 4 bottom quick-action pills:
    /// `0 = Like`, `1 = Lyrics`, `2 = Queue`, `3 = Devices`.
    NowPlayingAction(usize),
    /// Lyrics line index.
    LyricsLine(usize),
    LyricsSyncButton,
    /// Queue track row index.
    QueueTrack(usize),
    /// Library top filter tab (`0..4`).
    LibraryTab(usize),
    /// Library grid card (4-col) or Liked Songs track row.
    LibraryItem(usize),
    /// Search TV keyboard `(row, col)`:
    /// rows 0..3 => cols 0..7; row 3 => cols 0..5 letters + col 5 EN/RU toggle;
    /// row 4 => cols 0..10 digits 0..9; row 5 => cols 0..4 (SPACE, DEL, CLR, GO).
    SearchKey(usize, usize),
    /// Search category filter pills (`0..5`).
    SearchFilter(usize),
    /// Search result rows.
    SearchResult(usize),
    /// Devices list rows: `0 = LG webOS TV (Native Player)`, `1..=N = Spotify Connect devices`.
    DeviceRow(usize),
    /// Devices footer utility pills: `0 = Language (EN/RU)`, `1 = Crossfade`, `2 = Logout`.
    DeviceFooter(usize),
    /// Login actions: `0 = Refresh QR`, `1 = Language (EN/RU)`.
    LoginAction(usize),
    /// Radio actions (`0 = Play Radio`, `1 = Queue All`).
    RadioAction(usize),
    /// Radio track rows.
    RadioTrack(usize),
    /// Jam controls (`0 = Back`, `1 = End Jam`, `2 = Guests`).
    JamAction(usize),
    /// ArtistDetail header actions (`0 = Play`, `1 = Shuffle`, `2 = Follow`, `3 = Artist Radio`).
    ArtistAction(usize),
    /// ArtistDetail popular tracks (`0..top_tracks.len().min(10)`).
    ArtistTrack(usize),
    /// ArtistDetail discography filter pills (`0 = All`, `1 = Albums`, `2 = Singles`, `3 = Appears On`).
    ArtistFilter(usize),
    /// ArtistDetail filtered discography release card index.
    ArtistRelease(usize),
    /// ArtistDetail related artist card index.
    ArtistRelated(usize),
}

/// Actions emitted by `UiState::handle_event` for `spotirust-app` to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    Navigate(ScreenId),
    OpenCollection {
        uri: String,
        title: String,
        subtitle: String,
        image_url: String,
        kind: ContentKind,
    },
    PlayCollectionShuffled(String),
    OpenArtist {
        artist_id: String,
        name: String,
        image_url: String,
    },
    ToggleFollowArtist {
        artist_id: String,
        currently_following: bool,
    },
    PlayArtistTopTracks {
        artist_id: String,
        start_index: usize,
        shuffle: bool,
    },
    PlayTrackNext(Track),
    AddTrackToQueue(Track),
    ToggleLikeTrack(Track),
    AddTrackToPlaylist {
        playlist_id: String,
        playlist_name: String,
        track_uri: String,
    },
    RemoveTrackFromPlaylist {
        playlist_id: String,
        track_uri: String,
    },
    OpenAlbumFromTrack(Track),
    Play,
    Pause,
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    SeekRelativeMs(i32),
    SeekMs(u32),
    CycleCrossfade,
    ToggleShuffle,
    CycleRepeat,
    ToggleLike,
    PlayUri(String),
    JumpToQueueIndex(usize),
    QueueUri(String),
    StartRadio(String),
    TransferDevice(String),
    VolumeDelta(i8),
    ToggleMute,
    EndJam,
    ToggleJamGuests,
    SearchQueryChanged {
        query: String,
        generation: u64,
    },
    RefreshPairing,
    ToggleLanguage,
    Logout,
    Quit,
}

/// Resolved search result entry shared between `state.rs` (Enter activation) and `render.rs`.
#[derive(Debug, Clone)]
pub struct ResolvedSearchItem {
    pub uri: String,
    pub title: String,
    pub subtitle: String,
    pub right_meta: String,
    pub image_url: String,
    pub kind: ContentKind,
}

/// Complete UI state for SpotiRust TV.
pub struct UiState {
    pub screen: ScreenId,
    pub history: Vec<ScreenId>,
    pub focus: FocusZone,
    pub user: UserProfile,
    pub home: HomeFeed,
    pub playback: PlaybackState,
    pub collection_detail: CollectionDetailState,
    pub artist_detail: ArtistDetailState,
    pub track_menu: Option<TrackContextMenuState>,
    pub enter_held_ms: Option<f32>,
    pub enter_long_triggered: bool,
    pub lyrics: Lyrics,
    pub lyrics_auto_sync: bool,
    pub lyrics_active_index: Option<usize>,
    lyrics_last_track_id: String,
    pub queue_up_next: Vec<Track>,
    pub library_tab: LibraryTab,
    pub liked_tracks: Vec<Track>,
    pub playlists: Vec<PlaylistSummary>,
    pub albums: Vec<AlbumSummary>,
    pub artists: Vec<ArtistSummary>,
    pub shows: Vec<ShowSummary>,
    pub search_query: String,
    pub search_results: SearchResults,
    pub search_gen: SearchGeneration,
    pub search_pending: bool,
    pub search_kb_ru: bool,
    pub search_filter: SearchFilter,
    pub radio: RadioStation,
    pub jam: JamSession,
    pub show_jam_guests: bool,
    pub devices: Vec<ConnectDevice>,
    pub login_auth_url: String,
    pub login_pairing_url: String,
    pub client_id_status: String,
    pub audio_quality_badge: String,
    pub connection_status: String,
    pub status_message: Option<String>,
    pub status_expires_ms: u64,
    pub offline: bool,
    pub rate_limit_until_ms: u64,
    pub scroll_y: f32,
    pub target_scroll_y: f32,
    pub rail_width: f32,
    pub crossfade_secs: u8,
    pub display_progress_ms: f64,
    pub now_playing_accent: Option<[u8; 3]>,
    pub now_playing_palette: Option<([u8; 3], [u8; 3], [u8; 3])>,
    pub screen_enter_anim: f32,
    pub focus_anim: f32,
    pub toast_anim: f32,
    pub collection_total: usize,
    pub ui_lang: Lang,
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiState {
    /// Clean production state starting on `ScreenId::Login` with zero demo/hardcoded data.
    pub fn new() -> Self {
        Self {
            screen: ScreenId::Login,
            history: Vec::with_capacity(24),
            focus: Self::default_focus_for(ScreenId::Login),
            user: UserProfile::default(),
            home: HomeFeed::default(),
            playback: PlaybackState::default(),
            collection_detail: CollectionDetailState::default(),
            artist_detail: ArtistDetailState::default(),
            track_menu: None,
            enter_held_ms: None,
            enter_long_triggered: false,
            lyrics: Lyrics::default(),
            lyrics_auto_sync: true,
            lyrics_active_index: None,
            lyrics_last_track_id: String::new(),
            queue_up_next: Vec::new(),
            library_tab: LibraryTab::Playlists,
            liked_tracks: Vec::new(),
            playlists: Vec::new(),
            albums: Vec::new(),
            artists: Vec::new(),
            shows: Vec::new(),
            search_query: String::new(),
            search_results: SearchResults::default(),
            search_gen: SearchGeneration::new(),
            search_pending: false,
            search_kb_ru: false,
            search_filter: SearchFilter::All,
            radio: RadioStation::default(),
            jam: JamSession::default(),
            show_jam_guests: false,
            devices: Vec::new(),
            login_auth_url: String::new(),
            login_pairing_url: String::new(),
            client_id_status: String::new(),
            audio_quality_badge: String::new(),
            connection_status: "Connecting...".to_string(),
            status_message: None,
            status_expires_ms: 0,
            offline: false,
            rate_limit_until_ms: 0,
            scroll_y: 0.0,
            target_scroll_y: 0.0,
            rail_width: crate::theme::RAIL_COLLAPSED_W,
            crossfade_secs: 0,
            display_progress_ms: 0.0,
            now_playing_accent: None,
            now_playing_palette: None,
            screen_enter_anim: 1.0,
            focus_anim: 1.0,
            toast_anim: 0.0,
            collection_total: 0,
            ui_lang: Lang::En,
        }
    }

    pub fn default_focus_for(screen: ScreenId) -> FocusZone {
        match screen {
            ScreenId::Home => FocusZone::HomeShortcut(0),
            ScreenId::CollectionDetail => FocusZone::CollectionAction(0),
            ScreenId::NowPlaying => FocusZone::NowPlayingTransport(2), // Play/Pause
            ScreenId::Lyrics => FocusZone::LyricsLine(0),
            ScreenId::Queue => FocusZone::QueueTrack(0),
            ScreenId::Library => FocusZone::LibraryTab(0),
            ScreenId::Search => FocusZone::SearchKey(0, 0),
            ScreenId::Devices => FocusZone::DeviceRow(0),
            ScreenId::Login => FocusZone::LoginAction(0),
            ScreenId::Radio => FocusZone::RadioAction(0),
            ScreenId::Jam => FocusZone::JamAction(0),
            ScreenId::ArtistDetail => FocusZone::ArtistAction(0),
        }
    }

    pub fn is_rail_expanded(&self) -> bool {
        matches!(self.focus, FocusZone::Rail(_))
    }

    pub fn navigate(&mut self, next: ScreenId) {
        if self.screen != next {
            if self.screen != ScreenId::Login {
                if self.history.len() >= 24 {
                    self.history.remove(0);
                }
                self.history.push(self.screen);
            }
            self.screen = next;
            self.focus = Self::default_focus_for(next);
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
            self.screen_enter_anim = 0.0;
            self.focus_anim = 0.0;
            if next == ScreenId::Lyrics {
                self.lyrics_auto_sync = true;
                self.sync_lyrics_viewport();
            }
        }
    }

    pub fn open_collection(
        &mut self,
        uri: String,
        title: String,
        subtitle: String,
        image_url: String,
        kind: ContentKind,
    ) {
        self.collection_detail = CollectionDetailState {
            uri,
            title,
            subtitle,
            image_url,
            kind,
            tracks: Vec::new(),
            loading: true,
        };
        self.collection_total = 0;
        self.navigate(ScreenId::CollectionDetail);
    }

    pub fn set_collection_tracks(&mut self, uri: &str, tracks: Vec<Track>) {
        if self.collection_detail.uri == uri || self.collection_detail.uri.is_empty() {
            self.collection_detail.tracks = tracks;
            self.collection_detail.loading = false;
            self.collection_total = self.collection_total.max(self.collection_detail.tracks.len());
            if let FocusZone::CollectionTrack(idx) = self.focus {
                let len = self.collection_detail.tracks.len();
                if len == 0 {
                    self.focus = FocusZone::CollectionAction(0);
                } else if idx >= len {
                    self.focus = FocusZone::CollectionTrack(len - 1);
                }
            }
            if self.screen == ScreenId::CollectionDetail {
                let max_s = self.max_scroll_for_screen();
                self.scroll_y = self.scroll_y.min(max_s);
                self.target_scroll_y = self.target_scroll_y.min(max_s);
                self.ensure_focus_visible();
                self.scroll_y = self.scroll_y.min(max_s);
                self.target_scroll_y = self.target_scroll_y.min(max_s);
            }
        }
    }

    /// Clamps Library focus and scroll bounds safely when `liked_tracks` or grid collections shrink.
    pub fn clamp_library_focus(&mut self) {
        let count = self.library_item_count();
        if let FocusZone::LibraryItem(idx) = self.focus {
            if count == 0 {
                self.focus = FocusZone::LibraryTab(self.library_tab.index());
            } else if idx >= count {
                self.focus = FocusZone::LibraryItem(count - 1);
            }
        }
        if self.screen == ScreenId::Library {
            let max_s = self.max_scroll_for_screen();
            self.scroll_y = self.scroll_y.min(max_s);
            self.target_scroll_y = self.target_scroll_y.min(max_s);
            self.ensure_focus_visible();
            self.scroll_y = self.scroll_y.min(max_s);
            self.target_scroll_y = self.target_scroll_y.min(max_s);
        }
    }

    pub fn append_collection_tracks(&mut self, uri: &str, tracks: Vec<Track>, total: usize) {
        if self.collection_detail.uri == uri {
            self.collection_detail.loading = false;
            self.collection_detail.tracks.extend(tracks);
            self.collection_total = total.max(self.collection_detail.tracks.len());
        }
    }

    /// Extracts the Spotify artist ID from a `spotify:artist:<id>` URI or raw ID.
    #[inline]
    pub fn extract_artist_id(uri_or_id: &str) -> Option<&str> {
        if let Some(id) = uri_or_id.strip_prefix("spotify:artist:") {
            if !id.is_empty() {
                return Some(id);
            }
        }
        None
    }

    /// Opens `ScreenId::ArtistDetail` in loading state for the specified artist.
    pub fn open_artist(&mut self, artist_id: String, name: String, image_url: String) {
        let images = if image_url.is_empty() {
            Vec::new()
        } else {
            vec![ImageRef {
                url: image_url,
                width: 640,
                height: 640,
            }]
        };
        let uri = format!("spotify:artist:{}", artist_id);
        self.artist_detail = ArtistDetailState {
            artist_id: artist_id.clone(),
            page: ArtistPage {
                artist: ArtistProfile {
                    id: artist_id,
                    uri,
                    name,
                    images,
                    genres: Vec::new(),
                    followers: 0,
                    popularity: 0,
                },
                top_tracks: Vec::new(),
                albums: Vec::new(),
                singles: Vec::new(),
                appears_on: Vec::new(),
                related_artists: Vec::new(),
                is_following: false,
            },
            loading: true,
            discography_filter: ArtistDiscographyFilter::All,
        };
        if self.screen == ScreenId::ArtistDetail {
            self.focus = FocusZone::ArtistAction(0);
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
            self.screen_enter_anim = 0.0;
            self.focus_anim = 0.0;
        } else {
            self.navigate(ScreenId::ArtistDetail);
        }
    }

    /// Populates `ScreenId::ArtistDetail` with fetched `ArtistPage` data.
    pub fn set_artist_page(&mut self, page: ArtistPage) {
        if self.artist_detail.artist_id.is_empty()
            || self.artist_detail.artist_id == page.artist.id
        {
            self.artist_detail.artist_id = page.artist.id.clone();
            self.artist_detail.page = page;
            self.artist_detail.loading = false;
            if self.screen == ScreenId::ArtistDetail {
                let max_s = self.max_scroll_for_screen();
                self.scroll_y = self.scroll_y.min(max_s);
                self.target_scroll_y = self.target_scroll_y.min(max_s);
                self.ensure_focus_visible();
            }
        }
    }

    /// Zero-allocation count of discography releases matching the active `ArtistDiscographyFilter`.
    pub fn artist_filtered_release_count(&self) -> usize {
        let p = &self.artist_detail.page;
        match self.artist_detail.discography_filter {
            ArtistDiscographyFilter::All => p.albums.len() + p.singles.len() + p.appears_on.len(),
            ArtistDiscographyFilter::Albums => p.albums.len(),
            ArtistDiscographyFilter::Singles => p.singles.len(),
            ArtistDiscographyFilter::AppearsOn => p.appears_on.len(),
        }
    }

    /// Zero-allocation indexed lookup into filtered discography releases.
    pub fn artist_filtered_release_at(&self, idx: usize) -> Option<&AlbumSummary> {
        let p = &self.artist_detail.page;
        match self.artist_detail.discography_filter {
            ArtistDiscographyFilter::All => {
                let mut rem = idx;
                if rem < p.albums.len() {
                    return p.albums.get(rem);
                }
                rem -= p.albums.len();
                if rem < p.singles.len() {
                    return p.singles.get(rem);
                }
                rem -= p.singles.len();
                p.appears_on.get(rem)
            }
            ArtistDiscographyFilter::Albums => p.albums.get(idx),
            ArtistDiscographyFilter::Singles => p.singles.get(idx),
            ArtistDiscographyFilter::AppearsOn => p.appears_on.get(idx),
        }
    }

    /// Shared vertical layout offsets inside `ScreenId::ArtistDetail`'s clipped scrollable body
    /// (relative to `ARTIST_BODY_TOP`). Returns `(discog_y, releases_y, related_y, total_h)`.
    pub fn artist_section_offsets(&self) -> (f32, f32, f32, f32) {
        let top_n = self.artist_detail.page.top_tracks.len().min(10);
        let discog_y = if top_n > 0 {
            32.0 + top_n as f32 * TRACK_ROW_STRIDE + 20.0
        } else {
            0.0
        };
        let releases_y = discog_y + 48.0;
        let rel_count = self.artist_filtered_release_count();
        let rel_rows = (rel_count + 4) / 5;
        let related_y = if rel_rows > 0 {
            releases_y + rel_rows as f32 * ARTIST_CARD_ROW_STEP + 16.0
        } else {
            releases_y + 36.0
        };
        let related_n = self.artist_detail.page.related_artists.len().min(5);
        let total_h = if related_n > 0 {
            related_y + 34.0 + ARTIST_RELATED_H + 16.0
        } else {
            related_y + 16.0
        };
        (discog_y, releases_y, related_y, total_h)
    }

    /// Returns the currently focused track and optional source playlist ID for the Track Context Menu.
    pub fn focused_track(&self) -> Option<(Track, Option<String>)> {
        match (self.screen, self.focus) {
            (ScreenId::CollectionDetail, FocusZone::CollectionTrack(idx)) => {
                let tr = self.collection_detail.tracks.get(idx)?.clone();
                let pl_id = self
                    .collection_detail
                    .uri
                    .strip_prefix("spotify:playlist:")
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                Some((tr, pl_id))
            }
            (ScreenId::Library, FocusZone::LibraryItem(idx))
                if self.library_tab == LibraryTab::LikedSongs =>
            {
                Some((self.liked_tracks.get(idx)?.clone(), None))
            }
            (ScreenId::Search, FocusZone::SearchResult(idx)) => match self.search_filter {
                SearchFilter::Tracks | SearchFilter::All => {
                    Some((self.search_results.tracks.get(idx)?.clone(), None))
                }
                _ => None,
            },
            (ScreenId::Queue, FocusZone::QueueTrack(idx)) => {
                Some((self.queue_up_next.get(idx)?.clone(), None))
            }
            (ScreenId::Radio, FocusZone::RadioTrack(idx)) => {
                Some((self.radio.tracks.get(idx)?.clone(), None))
            }
            (ScreenId::ArtistDetail, FocusZone::ArtistTrack(idx)) => {
                Some((self.artist_detail.page.top_tracks.get(idx)?.clone(), None))
            }
            _ => None,
        }
    }

    /// Opens the modal Track Context Menu for the currently focused track.
    pub fn open_track_menu(&mut self) -> bool {
        let Some((track, source_playlist_id)) = self.focused_track() else {
            return false;
        };
        let is_liked = track.liked || self.liked_tracks.iter().any(|t| t.id == track.id);
        self.track_menu = Some(TrackContextMenuState {
            track,
            source_playlist_id,
            is_liked,
            selected_idx: 0,
            picking_playlist: false,
            playlist_idx: 0,
            return_focus: self.focus,
        });
        true
    }

    pub fn clear_lyrics(&mut self) {
        self.lyrics = Lyrics::default();
        self.lyrics_active_index = None;
        self.lyrics_auto_sync = true;
        if self.screen == ScreenId::Lyrics {
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
        }
    }

    /// Synchronizes smooth interpolated timeline (`display_progress_ms`) with an authoritative
    /// playback position. Snaps on seek/track change or >1200ms drift; gently slews otherwise
    /// so the progress bar and synced lyrics never jump or jitter backwards.
    pub fn sync_progress(&mut self, authoritative_ms: u32, snap: bool) {
        self.playback.progress_ms = authoritative_ms;
        let auth = authoritative_ms as f64;
        if snap || !self.playback.is_playing || (self.display_progress_ms - auth).abs() > 1200.0 {
            self.display_progress_ms = auth;
        } else if auth > self.display_progress_ms {
            // Gently pull forward without abrupt jump
            self.display_progress_ms += (auth - self.display_progress_ms) * 0.35;
        } else if self.display_progress_ms - auth > 350.0 {
            // Only pull back if significantly ahead (prevents poll jitter bounce)
            self.display_progress_ms -= (self.display_progress_ms - auth) * 0.25;
        }
    }

    pub fn display_progress_u32(&self) -> u32 {
        let dur = self.playback.track.as_ref().map(|t| t.duration_ms).unwrap_or(u32::MAX);
        if (self.playback.progress_ms as f64 - self.display_progress_ms).abs() > 1500.0 {
            self.playback.progress_ms.min(dur)
        } else if self.display_progress_ms > 0.0 {
            (self.display_progress_ms.round() as u32).min(dur)
        } else {
            self.playback.progress_ms.min(dur)
        }
    }

    pub fn display_progress_f32(&self) -> f32 {
        let dur = self
            .playback
            .track
            .as_ref()
            .map(|t| t.duration_ms)
            .unwrap_or(u32::MAX) as f64;
        let val = if (self.playback.progress_ms as f64 - self.display_progress_ms).abs() > 1500.0
            || (self.display_progress_ms == 0.0 && self.playback.progress_ms > 0)
        {
            self.playback.progress_ms as f64
        } else {
            self.display_progress_ms
        };
        val.clamp(0.0, dur) as f32
    }

    pub fn go_back(&mut self) -> Option<ScreenId> {
        if let Some(prev) = self.history.pop() {
            self.screen = prev;
            self.focus = Self::default_focus_for(prev);
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
            Some(prev)
        } else if self.screen != ScreenId::Home && self.screen != ScreenId::Login {
            self.screen = ScreenId::Home;
            self.focus = Self::default_focus_for(ScreenId::Home);
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
            Some(ScreenId::Home)
        } else {
            None
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>, now_ms: u64, ttl_ms: u64) {
        self.status_message = Some(msg.into());
        self.status_expires_ms = now_ms.saturating_add(ttl_ms);
    }

    pub fn clear_expired_status(&mut self, now_ms: u64) {
        let _ = self.clear_expired_status_changed(now_ms);
    }

    /// Clears expired toast/rate-limit banners and returns `true` if visible UI state changed.
    pub fn clear_expired_status_changed(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        if self.status_expires_ms > 0 && now_ms >= self.status_expires_ms {
            if self.status_message.take().is_some() {
                changed = true;
            }
            self.status_expires_ms = 0;
        }
        if self.rate_limit_until_ms > 0 && now_ms >= self.rate_limit_until_ms {
            self.rate_limit_until_ms = 0;
            changed = true;
        }
        changed
    }

    pub fn set_rate_limit(&mut self, until_ms: u64) {
        self.rate_limit_until_ms = until_ms;
    }

    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    /// Replaces loaded lyrics and re-enables live auto-sync.
    pub fn set_lyrics(&mut self, lyrics: Lyrics) {
        self.lyrics_last_track_id = lyrics.track_id.clone();
        self.lyrics = lyrics;
        self.lyrics_auto_sync = true;
        self.lyrics_active_index = self.active_lyric_index();
        self.sync_lyrics_viewport();
    }

    /// Returns the currently active synced lyric line index for `playback.progress_ms`.
    pub fn active_lyric_index(&self) -> Option<usize> {
        let progress = self.display_progress_u32();
        self.lyrics
            .lines
            .iter()
            .enumerate()
            .rev()
            .find(|(_, l)| l.start_ms.map(|ms| ms <= progress).unwrap_or(false))
            .map(|(i, _)| i)
    }

    /// Advances synced lyrics tracking when `lyrics_auto_sync` is active and resets on track change.
    pub fn sync_lyrics_viewport(&mut self) {
        let _ = self.sync_lyrics_viewport_changed();
    }

    /// Advances synced lyrics tracking and returns `true` iff visible lyrics state changed.
    pub fn sync_lyrics_viewport_changed(&mut self) -> bool {
        let cur_track_id = self
            .playback
            .track
            .as_ref()
            .map(|t| t.id.as_str())
            .filter(|id| !id.is_empty())
            .unwrap_or(self.lyrics.track_id.as_str());
        if !cur_track_id.is_empty() && cur_track_id != self.lyrics_last_track_id {
            self.lyrics_last_track_id.clear();
            self.lyrics_last_track_id.push_str(cur_track_id);
            self.lyrics_auto_sync = true;
        }
        if !self.lyrics_auto_sync || self.lyrics.lines.is_empty() {
            return false;
        }
        let mut changed = false;
        if let Some(active_idx) = self.active_lyric_index() {
            if self.lyrics_active_index != Some(active_idx) {
                self.lyrics_active_index = Some(active_idx);
                changed = true;
            }
            if self.screen == ScreenId::Lyrics {
                if matches!(self.focus, FocusZone::LyricsLine(_))
                    && self.focus != FocusZone::LyricsLine(active_idx)
                {
                    self.focus = FocusZone::LyricsLine(active_idx);
                    changed = true;
                }
                let desired_scroll = (active_idx as f32 * 64.0 - 180.0).max(0.0);
                if (self.target_scroll_y - desired_scroll).abs() >= 0.01 {
                    self.target_scroll_y = desired_scroll;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Smoothly advances vertical scroll, lyrics auto-sync, and collapsible rail width interpolation.
    pub fn tick(&mut self, dt_secs: f32) {
        let _ = self.tick_changed(dt_secs);
    }

    /// Advances animations/auto-sync only when needed and returns `true` iff any visible UI state changed.
    pub fn tick_changed(&mut self, dt_secs: f32) -> bool {
        let mut changed = false;
        let clamped_dt = dt_secs.clamp(0.0, 0.1);

        // Smooth 60 FPS timeline interpolation while playing
        if self.playback.is_playing {
            let dur = self
                .playback
                .track
                .as_ref()
                .map(|t| t.duration_ms as f64)
                .unwrap_or(0.0);
            if dur > 0.0 {
                let prev = self.display_progress_ms;
                if (self.display_progress_ms - self.playback.progress_ms as f64).abs() > 1500.0 {
                    self.display_progress_ms = self.playback.progress_ms as f64;
                }
                self.display_progress_ms =
                    (self.display_progress_ms + clamped_dt as f64 * 1000.0).min(dur);
                if matches!(self.screen, ScreenId::NowPlaying | ScreenId::Lyrics)
                    && (self.display_progress_ms - prev).abs() >= 1.0
                {
                    changed = true;
                }
            }
        } else {
            self.display_progress_ms = self.playback.progress_ms as f64;
        }

        if self.sync_lyrics_viewport_changed() {
            changed = true;
        }

        // Softer exponential ease for lyrics scroll (eliminates abrupt jumps)
        let scroll_speed = if self.screen == ScreenId::Lyrics { 9.5 } else { 14.0 };
        let scroll_alpha = (clamped_dt * scroll_speed).clamp(0.05, 1.0);
        let alpha = (clamped_dt * 14.0).clamp(0.05, 1.0);

        let scroll_diff = self.target_scroll_y - self.scroll_y;
        if scroll_diff != 0.0 {
            if scroll_diff.abs() < 0.5 {
                self.scroll_y = self.target_scroll_y;
            } else {
                self.scroll_y += scroll_diff * scroll_alpha;
                if (self.target_scroll_y - self.scroll_y).abs() < 0.5 {
                    self.scroll_y = self.target_scroll_y;
                }
            }
            changed = true;
        }

        let target_rail = if self.is_rail_expanded() {
            crate::theme::RAIL_EXPANDED_W
        } else {
            crate::theme::RAIL_COLLAPSED_W
        };
        let rail_diff = target_rail - self.rail_width;
        if rail_diff != 0.0 {
            if rail_diff.abs() < 0.5 {
                self.rail_width = target_rail;
            } else {
                self.rail_width += rail_diff * alpha;
                if (target_rail - self.rail_width).abs() < 0.5 {
                    self.rail_width = target_rail;
                }
            }
            changed = true;
        }

        // Subtle screen enter & focus settle micro-animations
        if self.screen_enter_anim < 1.0 {
            self.screen_enter_anim = (self.screen_enter_anim + clamped_dt * 5.5).min(1.0);
            changed = true;
        }
        if self.focus_anim < 1.0 {
            self.focus_anim = (self.focus_anim + clamped_dt * 7.5).min(1.0);
            changed = true;
        }
        let target_toast = if self.status_message.is_some() { 1.0 } else { 0.0 };
        let toast_diff = target_toast - self.toast_anim;
        if toast_diff.abs() > 0.01 {
            self.toast_anim = (self.toast_anim + toast_diff * (clamped_dt * 12.0).clamp(0.08, 1.0)).clamp(0.0, 1.0);
            if (target_toast - self.toast_anim).abs() <= 0.02 {
                self.toast_anim = target_toast;
            }
            changed = true;
        }

        // Long-press OK (>= 450 ms) opens the Track Context Menu
        if let Some(ref mut held_ms) = self.enter_held_ms {
            if !self.enter_long_triggered {
                *held_ms += clamped_dt * 1000.0;
                if *held_ms >= 450.0 {
                    self.enter_long_triggered = true;
                    if self.open_track_menu() {
                        changed = true;
                    }
                }
            }
        }

        changed
    }

    /// Returns `true` while smooth scroll, rail, screen, focus, toast, or long-press timer is active.
    pub fn is_animating(&self) -> bool {
        let target_rail = if self.is_rail_expanded() {
            crate::theme::RAIL_EXPANDED_W
        } else {
            crate::theme::RAIL_COLLAPSED_W
        };
        let target_toast = if self.status_message.is_some() { 1.0 } else { 0.0 };
        (self.target_scroll_y - self.scroll_y).abs() >= 0.5
            || (target_rail - self.rail_width).abs() >= 0.5
            || self.screen_enter_anim < 1.0
            || self.focus_anim < 1.0
            || (target_toast - self.toast_anim).abs() > 0.01
            || (self.enter_held_ms.is_some() && !self.enter_long_triggered)
    }

    /// Builds up to 8 Quick-Access shortcut tiles for the Spotify TV 2×4 top grid.
    pub fn resolved_home_shortcuts(&self) -> Vec<ShortcutCard> {
        let mut items: Vec<ShortcutCard> = self.home.shortcuts.iter().take(8).cloned().collect();
        let palette: [[u8; 3]; 8] = [
            [90, 56, 186],
            [186, 82, 62],
            [42, 148, 98],
            [62, 118, 188],
            [176, 128, 48],
            [146, 72, 168],
            [52, 148, 164],
            [168, 76, 108],
        ];
        if items.len() < 8 && !self.liked_tracks.is_empty() {
            if !items.iter().any(|c| c.kind == ContentKind::LikedSongs) {
                items.insert(
                    0,
                    ShortcutCard {
                        id: "liked".into(),
                        uri: "spotify:collection:tracks".into(),
                        title: spotirust_core::i18n::strings(self.ui_lang)
                            .library_liked_songs
                            .into(),
                        subtitle: format!("{} songs", self.liked_tracks.len()),
                        kind: ContentKind::LikedSongs,
                        image_url: String::new(),
                        accent_rgb: palette[0],
                    },
                );
            }
        }
        for (i, pl) in self.playlists.iter().enumerate() {
            if items.len() >= 8 {
                break;
            }
            if !items.iter().any(|c| c.uri == pl.uri) {
                items.push(ShortcutCard {
                    id: pl.id.clone(),
                    uri: pl.uri.clone(),
                    title: pl.name.clone(),
                    subtitle: format!("{} songs", pl.total_tracks),
                    kind: ContentKind::Playlist,
                    image_url: pl.best_image_url().unwrap_or("").to_string(),
                    accent_rgb: palette[(i + 1) % palette.len()],
                });
            }
        }
        for (i, al) in self.albums.iter().enumerate() {
            if items.len() >= 8 {
                break;
            }
            if !items.iter().any(|c| c.uri == al.uri) {
                items.push(ShortcutCard {
                    id: al.id.clone(),
                    uri: al.uri.clone(),
                    title: al.name.clone(),
                    subtitle: al.year().unwrap_or("Album").to_string(),
                    kind: ContentKind::Album,
                    image_url: al.best_image_url().unwrap_or("").to_string(),
                    accent_rgb: palette[(i + 4) % palette.len()],
                });
            }
        }
        items.truncate(8);
        items
    }

    /// Builds up to 3 clean 5-card horizontal shelves (`Recently Played`, `Your Playlists`, `Saved Albums`).
    pub fn resolved_home_shelves(&self) -> Vec<(String, Vec<ShortcutCard>)> {
        let mut out: Vec<(String, Vec<ShortcutCard>)> = Vec::new();
        let palette: [[u8; 3]; 5] = [
            [188, 88, 68],
            [68, 136, 202],
            [52, 168, 112],
            [156, 86, 184],
            [192, 142, 62],
        ];

        // Shelf 0: Recently Played
        let mut s0_title = String::from("Recently Played");
        let mut s0_items: Vec<ShortcutCard> = Vec::new();
        if let Some(first) = self.home.shelves.first() {
            if !first.title.is_empty() {
                s0_title = first.title.clone();
            }
            s0_items.extend(first.items.iter().take(5).cloned());
        }
        if s0_items.is_empty() {
            s0_items.extend(self.home.shortcuts.iter().take(5).cloned());
        }
        if !s0_items.is_empty() {
            out.push((s0_title, s0_items));
        }

        // Shelf 1: Your Playlists
        let mut s1_items: Vec<ShortcutCard> = self
            .playlists
            .iter()
            .take(5)
            .enumerate()
            .map(|(i, pl)| ShortcutCard {
                id: pl.id.clone(),
                uri: pl.uri.clone(),
                title: pl.name.clone(),
                subtitle: format!("Playlist · {} songs", pl.total_tracks),
                kind: ContentKind::Playlist,
                image_url: pl.best_image_url().unwrap_or("").to_string(),
                accent_rgb: palette[i % palette.len()],
            })
            .collect();
        if s1_items.is_empty() && self.home.shelves.len() > 1 {
            s1_items.extend(self.home.shelves[1].items.iter().take(5).cloned());
        }
        if !s1_items.is_empty() {
            out.push((String::from("Your Playlists"), s1_items));
        }

        // Shelf 2: Saved Albums / Made for You
        let mut s2_items: Vec<ShortcutCard> = self
            .albums
            .iter()
            .take(5)
            .enumerate()
            .map(|(i, al)| ShortcutCard {
                id: al.id.clone(),
                uri: al.uri.clone(),
                title: al.name.clone(),
                subtitle: format!("Album · {}", al.year().unwrap_or("")),
                kind: ContentKind::Album,
                image_url: al.best_image_url().unwrap_or("").to_string(),
                accent_rgb: palette[(i + 2) % palette.len()],
            })
            .collect();
        if s2_items.is_empty() && self.home.shelves.len() > 2 {
            s2_items.extend(self.home.shelves[2].items.iter().take(5).cloned());
        }
        if !s2_items.is_empty() {
            out.push((String::from("Saved Albums"), s2_items));
        }

        out
    }

    /// Resolves filtered search items in deterministic display order.
    pub fn resolved_search_items(&self) -> Vec<ResolvedSearchItem> {
        let mut items = Vec::new();
        let push_tracks = |out: &mut Vec<ResolvedSearchItem>| {
            for tr in &self.search_results.tracks {
                out.push(ResolvedSearchItem {
                    uri: tr.uri.clone(),
                    title: tr.name.clone(),
                    subtitle: tr.artists_display(),
                    right_meta: tr.duration_display(),
                    image_url: tr.album.best_image_url().unwrap_or("").to_string(),
                    kind: ContentKind::Track,
                });
            }
        };
        let push_playlists = |out: &mut Vec<ResolvedSearchItem>| {
            for pl in &self.search_results.playlists {
                out.push(ResolvedSearchItem {
                    uri: pl.uri.clone(),
                    title: pl.name.clone(),
                    subtitle: format!("Playlist · {} tracks", pl.total_tracks),
                    right_meta: String::new(),
                    image_url: pl.best_image_url().unwrap_or("").to_string(),
                    kind: ContentKind::Playlist,
                });
            }
        };
        let push_albums = |out: &mut Vec<ResolvedSearchItem>| {
            for al in &self.search_results.albums {
                out.push(ResolvedSearchItem {
                    uri: al.uri.clone(),
                    title: al.name.clone(),
                    subtitle: format!("Album · {}", al.year().unwrap_or("")),
                    right_meta: String::new(),
                    image_url: al.best_image_url().unwrap_or("").to_string(),
                    kind: ContentKind::Album,
                });
            }
        };
        let push_artists = |out: &mut Vec<ResolvedSearchItem>| {
            for ar in &self.search_results.artists {
                out.push(ResolvedSearchItem {
                    uri: ar.uri.clone(),
                    title: ar.name.clone(),
                    subtitle: String::from("Artist"),
                    right_meta: String::new(),
                    image_url: String::new(),
                    kind: ContentKind::Artist,
                });
            }
        };

        match self.search_filter {
            SearchFilter::All => {
                push_tracks(&mut items);
                push_playlists(&mut items);
                push_albums(&mut items);
                push_artists(&mut items);
            }
            SearchFilter::Tracks => push_tracks(&mut items),
            SearchFilter::Playlists => push_playlists(&mut items),
            SearchFilter::Albums => push_albums(&mut items),
            SearchFilter::Artists => push_artists(&mut items),
        }
        items
    }

    /// Zero-allocation shortcut count matching `resolved_home_shortcuts().len()`.
    pub fn home_shortcut_count(&self) -> usize {
        let mut uris: [&str; 8] = [""; 8];
        let mut len = 0usize;
        let mut has_liked = false;
        for c in self.home.shortcuts.iter().take(8) {
            if c.kind == ContentKind::LikedSongs {
                has_liked = true;
            }
            uris[len] = c.uri.as_str();
            len += 1;
        }
        if len < 8 && !self.liked_tracks.is_empty() && !has_liked {
            uris[len] = "spotify:collection:tracks";
            len += 1;
        }
        for pl in &self.playlists {
            if len >= 8 {
                break;
            }
            let u = pl.uri.as_str();
            if !uris[..len].contains(&u) {
                uris[len] = u;
                len += 1;
            }
        }
        for al in &self.albums {
            if len >= 8 {
                break;
            }
            let u = al.uri.as_str();
            if !uris[..len].contains(&u) {
                uris[len] = u;
                len += 1;
            }
        }
        len
    }

    /// Zero-allocation shelf item counts matching `resolved_home_shelves()`.
    /// Returns `(lens, shelf_count)` where `lens[0..shelf_count]` are the lengths of each visible shelf.
    pub fn home_shelf_lens(&self) -> ([usize; 3], usize) {
        let mut lens = [0usize; 3];
        let mut count = 0usize;

        // Shelf 0: Recently Played
        let mut s0_len = self
            .home
            .shelves
            .first()
            .map(|s| s.items.len().min(5))
            .unwrap_or(0);
        if s0_len == 0 {
            s0_len = self.home.shortcuts.len().min(5);
        }
        if s0_len > 0 {
            lens[count] = s0_len;
            count += 1;
        }

        // Shelf 1: Your Playlists
        let mut s1_len = self.playlists.len().min(5);
        if s1_len == 0 && self.home.shelves.len() > 1 {
            s1_len = self.home.shelves[1].items.len().min(5);
        }
        if s1_len > 0 {
            lens[count] = s1_len;
            count += 1;
        }

        // Shelf 2: Saved Albums / Made for You
        let mut s2_len = self.albums.len().min(5);
        if s2_len == 0 && self.home.shelves.len() > 2 {
            s2_len = self.home.shelves[2].items.len().min(5);
        }
        if s2_len > 0 {
            lens[count] = s2_len;
            count += 1;
        }

        (lens, count)
    }

    /// Zero-allocation count matching `resolved_search_items().len()`.
    pub fn resolved_search_item_count(&self) -> usize {
        match self.search_filter {
            SearchFilter::All => {
                self.search_results.tracks.len()
                    + self.search_results.playlists.len()
                    + self.search_results.albums.len()
                    + self.search_results.artists.len()
            }
            SearchFilter::Tracks => self.search_results.tracks.len(),
            SearchFilter::Playlists => self.search_results.playlists.len(),
            SearchFilter::Albums => self.search_results.albums.len(),
            SearchFilter::Artists => self.search_results.artists.len(),
        }
    }

    /// Resolves only the single `ShortcutCard` at `target_idx` (matching `resolved_home_shortcuts().get(target_idx)`)
    /// without allocating a `Vec` or cloning any other card.
    pub fn home_shortcut_at(&self, target_idx: usize) -> Option<ShortcutCard> {
        if target_idx >= 8 {
            return None;
        }
        const PALETTE: [[u8; 3]; 8] = [
            [90, 56, 186],
            [186, 82, 62],
            [42, 148, 98],
            [62, 118, 188],
            [176, 128, 48],
            [146, 72, 168],
            [52, 148, 164],
            [168, 76, 108],
        ];
        let base_len = self.home.shortcuts.len().min(8);
        let has_liked_in_base = self
            .home
            .shortcuts
            .iter()
            .take(base_len)
            .any(|c| c.kind == ContentKind::LikedSongs);
        let insert_liked = base_len < 8 && !self.liked_tracks.is_empty() && !has_liked_in_base;

        if insert_liked {
            if target_idx == 0 {
                return Some(ShortcutCard {
                    id: "liked".into(),
                    uri: "spotify:collection:tracks".into(),
                    title: spotirust_core::i18n::strings(self.ui_lang)
                        .library_liked_songs
                        .into(),
                    subtitle: format!("{} songs", self.liked_tracks.len()),
                    kind: ContentKind::LikedSongs,
                    image_url: String::new(),
                    accent_rgb: PALETTE[0],
                });
            }
            if target_idx - 1 < base_len {
                return self.home.shortcuts.get(target_idx - 1).cloned();
            }
        } else if target_idx < base_len {
            return self.home.shortcuts.get(target_idx).cloned();
        }

        // Track already-present URIs on the stack so deduplication matches `resolved_home_shortcuts`.
        let mut uris: [&str; 8] = [""; 8];
        let mut len = 0usize;
        if insert_liked {
            uris[len] = "spotify:collection:tracks";
            len += 1;
        }
        for c in self.home.shortcuts.iter().take(base_len) {
            uris[len] = c.uri.as_str();
            len += 1;
        }
        for (i, pl) in self.playlists.iter().enumerate() {
            if len >= 8 {
                break;
            }
            let u = pl.uri.as_str();
            if !uris[..len].contains(&u) {
                if len == target_idx {
                    return Some(ShortcutCard {
                        id: pl.id.clone(),
                        uri: pl.uri.clone(),
                        title: pl.name.clone(),
                        subtitle: format!("{} songs", pl.total_tracks),
                        kind: ContentKind::Playlist,
                        image_url: pl.best_image_url().unwrap_or("").to_string(),
                        accent_rgb: PALETTE[(i + 1) % PALETTE.len()],
                    });
                }
                uris[len] = u;
                len += 1;
            }
        }
        for (i, al) in self.albums.iter().enumerate() {
            if len >= 8 {
                break;
            }
            let u = al.uri.as_str();
            if !uris[..len].contains(&u) {
                if len == target_idx {
                    return Some(ShortcutCard {
                        id: al.id.clone(),
                        uri: al.uri.clone(),
                        title: al.name.clone(),
                        subtitle: al.year().unwrap_or("Album").to_string(),
                        kind: ContentKind::Album,
                        image_url: al.best_image_url().unwrap_or("").to_string(),
                        accent_rgb: PALETTE[(i + 4) % PALETTE.len()],
                    });
                }
                uris[len] = u;
                len += 1;
            }
        }
        None
    }

    /// Resolves only the single `ShortcutCard` at `(s_idx, c_idx)` (matching `resolved_home_shelves()`)
    /// without allocating any shelf `Vec`s or cloning unrelated cards.
    pub fn home_shelf_item_at(&self, s_idx: usize, c_idx: usize) -> Option<ShortcutCard> {
        if c_idx >= 5 {
            return None;
        }
        const PALETTE: [[u8; 3]; 5] = [
            [188, 88, 68],
            [68, 136, 202],
            [52, 168, 112],
            [156, 86, 184],
            [192, 142, 62],
        ];
        let mut cur_shelf = 0usize;

        // Shelf 0: Recently Played
        let s0_from_shelf = self
            .home
            .shelves
            .first()
            .map(|s| s.items.len().min(5))
            .unwrap_or(0);
        let s0_len = if s0_from_shelf > 0 {
            s0_from_shelf
        } else {
            self.home.shortcuts.len().min(5)
        };
        if s0_len > 0 {
            if cur_shelf == s_idx {
                return if s0_from_shelf > 0 {
                    self.home.shelves.first()?.items.get(c_idx).cloned()
                } else {
                    self.home.shortcuts.get(c_idx).cloned()
                };
            }
            cur_shelf += 1;
        }

        // Shelf 1: Your Playlists
        let s1_from_pl = self.playlists.len().min(5);
        let s1_len = if s1_from_pl > 0 {
            s1_from_pl
        } else if self.home.shelves.len() > 1 {
            self.home.shelves[1].items.len().min(5)
        } else {
            0
        };
        if s1_len > 0 {
            if cur_shelf == s_idx {
                return if s1_from_pl > 0 {
                    let pl = self.playlists.get(c_idx)?;
                    Some(ShortcutCard {
                        id: pl.id.clone(),
                        uri: pl.uri.clone(),
                        title: pl.name.clone(),
                        subtitle: format!("Playlist · {} songs", pl.total_tracks),
                        kind: ContentKind::Playlist,
                        image_url: pl.best_image_url().unwrap_or("").to_string(),
                        accent_rgb: PALETTE[c_idx % PALETTE.len()],
                    })
                } else {
                    self.home.shelves.get(1)?.items.get(c_idx).cloned()
                };
            }
            cur_shelf += 1;
        }

        // Shelf 2: Saved Albums / Made for You
        let s2_from_al = self.albums.len().min(5);
        let s2_len = if s2_from_al > 0 {
            s2_from_al
        } else if self.home.shelves.len() > 2 {
            self.home.shelves[2].items.len().min(5)
        } else {
            0
        };
        if s2_len > 0 && cur_shelf == s_idx {
            return if s2_from_al > 0 {
                let al = self.albums.get(c_idx)?;
                Some(ShortcutCard {
                    id: al.id.clone(),
                    uri: al.uri.clone(),
                    title: al.name.clone(),
                    subtitle: format!("Album · {}", al.year().unwrap_or("")),
                    kind: ContentKind::Album,
                    image_url: al.best_image_url().unwrap_or("").to_string(),
                    accent_rgb: PALETTE[(c_idx + 2) % PALETTE.len()],
                })
            } else {
                self.home.shelves.get(2)?.items.get(c_idx).cloned()
            };
        }

        None
    }

    /// Resolves only the single `ResolvedSearchItem` at `idx` (matching `resolved_search_items().get(idx)`)
    /// without allocating a `Vec` or cloning unrelated search results.
    pub fn search_item_at(&self, idx: usize) -> Option<ResolvedSearchItem> {
        let map_track = |tr: &Track| ResolvedSearchItem {
            uri: tr.uri.clone(),
            title: tr.name.clone(),
            subtitle: tr.artists_display(),
            right_meta: tr.duration_display(),
            image_url: tr.album.best_image_url().unwrap_or("").to_string(),
            kind: ContentKind::Track,
        };
        let map_playlist = |pl: &PlaylistSummary| ResolvedSearchItem {
            uri: pl.uri.clone(),
            title: pl.name.clone(),
            subtitle: format!("Playlist · {} tracks", pl.total_tracks),
            right_meta: String::new(),
            image_url: pl.best_image_url().unwrap_or("").to_string(),
            kind: ContentKind::Playlist,
        };
        let map_album = |al: &AlbumSummary| ResolvedSearchItem {
            uri: al.uri.clone(),
            title: al.name.clone(),
            subtitle: format!("Album · {}", al.year().unwrap_or("")),
            right_meta: String::new(),
            image_url: al.best_image_url().unwrap_or("").to_string(),
            kind: ContentKind::Album,
        };
        let map_artist = |ar: &ArtistSummary| ResolvedSearchItem {
            uri: ar.uri.clone(),
            title: ar.name.clone(),
            subtitle: String::from("Artist"),
            right_meta: String::new(),
            image_url: String::new(),
            kind: ContentKind::Artist,
        };

        match self.search_filter {
            SearchFilter::All => {
                let mut rem = idx;
                if rem < self.search_results.tracks.len() {
                    return Some(map_track(&self.search_results.tracks[rem]));
                }
                rem -= self.search_results.tracks.len();
                if rem < self.search_results.playlists.len() {
                    return Some(map_playlist(&self.search_results.playlists[rem]));
                }
                rem -= self.search_results.playlists.len();
                if rem < self.search_results.albums.len() {
                    return Some(map_album(&self.search_results.albums[rem]));
                }
                rem -= self.search_results.albums.len();
                self.search_results.artists.get(rem).map(map_artist)
            }
            SearchFilter::Tracks => self.search_results.tracks.get(idx).map(map_track),
            SearchFilter::Playlists => self.search_results.playlists.get(idx).map(map_playlist),
            SearchFilter::Albums => self.search_results.albums.get(idx).map(map_album),
            SearchFilter::Artists => self.search_results.artists.get(idx).map(map_artist),
        }
    }

    pub fn library_item_count(&self) -> usize {
        match self.library_tab {
            LibraryTab::Playlists => 1 + self.playlists.len(),
            LibraryTab::LikedSongs => self.liked_tracks.len(),
            LibraryTab::Albums => self.albums.len(),
            LibraryTab::Artists => self.artists.len(),
            LibraryTab::Podcasts => self.shows.len(),
        }
    }

    /// Bottom Y coordinate of the scrollable content viewport (shared with `render.rs`).
    #[inline]
    pub fn content_bottom_limit(&self) -> f32 {
        LOGICAL_HEIGHT - 8.0
    }

    /// Exact maximum scroll offset for the active screen based on item count and shared stride.
    pub fn max_scroll_for_screen(&self) -> f32 {
        let limit_y = self.content_bottom_limit();
        match self.screen {
            ScreenId::CollectionDetail => {
                let vis = (limit_y - COLLECTION_LIST_TOP).max(TRACK_ROW_H);
                let total_h = self.collection_detail.tracks.len() as f32 * TRACK_ROW_STRIDE;
                (total_h - vis).max(0.0)
            }
            ScreenId::Library => {
                if self.library_tab == LibraryTab::LikedSongs {
                    let vis = (limit_y - LIKED_LIST_TOP).max(TRACK_ROW_H);
                    let total_h = self.liked_tracks.len() as f32 * TRACK_ROW_STRIDE;
                    (total_h - vis).max(0.0)
                } else {
                    let vis = (limit_y - LIB_GRID_TOP).max(LIB_GRID_CARD_H);
                    let count = self.library_item_count();
                    let rows = (count + 4) / 5;
                    let total_h = rows as f32 * LIB_GRID_ROW_STEP;
                    (total_h - vis).max(0.0)
                }
            }
            ScreenId::Queue => {
                let vis = (limit_y - QUEUE_LIST_TOP).max(TRACK_ROW_H);
                let total_h = self.queue_up_next.len() as f32 * TRACK_ROW_STRIDE;
                (total_h - vis).max(0.0)
            }
            ScreenId::Search => {
                let vis = (limit_y - SEARCH_LIST_TOP).max(SEARCH_ROW_H);
                let total_h = self.resolved_search_item_count() as f32 * SEARCH_ROW_STRIDE;
                (total_h - vis).max(0.0)
            }
            ScreenId::Radio => {
                let vis = (limit_y - RADIO_LIST_TOP).max(TRACK_ROW_H);
                let total_h = self.radio.tracks.len() as f32 * TRACK_ROW_STRIDE;
                (total_h - vis).max(0.0)
            }
            ScreenId::Lyrics => {
                let vis = (limit_y - LYRICS_LIST_TOP).max(LYRICS_ROW_STRIDE);
                let total_h = self.lyrics.lines.len() as f32 * LYRICS_ROW_STRIDE;
                (total_h - vis).max(0.0)
            }
            ScreenId::ArtistDetail => {
                let vis = (limit_y - ARTIST_BODY_TOP).max(TRACK_ROW_H);
                let (_, _, _, total_h) = self.artist_section_offsets();
                (total_h - vis).max(0.0)
            }
            ScreenId::Home => 640.0,
            _ => 0.0,
        }
    }

    /// Keeps the currently focused item cleanly within the visible 10-foot viewport.
    pub fn ensure_focus_visible(&mut self) {
        let limit_y = self.content_bottom_limit();
        match (self.screen, self.focus) {
            (ScreenId::Home, FocusZone::HomeShortcut(_)) => {
                self.target_scroll_y = 0.0;
            }
            (ScreenId::Home, FocusZone::HomeShelf(s_idx, _)) => {
                let desired = match s_idx {
                    0 => 0.0,
                    1 => 290.0,
                    _ => 590.0,
                };
                self.target_scroll_y = desired;
            }
            (ScreenId::CollectionDetail, FocusZone::CollectionAction(_)) => {
                self.target_scroll_y = 0.0;
            }
            (ScreenId::CollectionDetail, FocusZone::CollectionTrack(idx)) => {
                let visible_h = (limit_y - COLLECTION_LIST_TOP).max(TRACK_ROW_H);
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    idx as f32 * TRACK_ROW_STRIDE,
                    TRACK_ROW_H,
                    visible_h,
                );
            }
            (ScreenId::Library, FocusZone::LibraryTab(_)) => {
                self.target_scroll_y = 0.0;
            }
            (ScreenId::Library, FocusZone::LibraryItem(idx)) => {
                if self.library_tab == LibraryTab::LikedSongs {
                    let visible_h = (limit_y - LIKED_LIST_TOP).max(TRACK_ROW_H);
                    scroll_item_into_view(
                        &mut self.target_scroll_y,
                        idx as f32 * TRACK_ROW_STRIDE,
                        TRACK_ROW_H,
                        visible_h,
                    );
                } else {
                    let row = idx / 5;
                    let visible_h = (limit_y - LIB_GRID_TOP).max(LIB_GRID_CARD_H);
                    scroll_item_into_view(
                        &mut self.target_scroll_y,
                        row as f32 * LIB_GRID_ROW_STEP,
                        LIB_GRID_CARD_H,
                        visible_h,
                    );
                }
            }
            (ScreenId::Queue, FocusZone::QueueTrack(idx)) => {
                let visible_h = (limit_y - QUEUE_LIST_TOP).max(TRACK_ROW_H);
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    idx as f32 * TRACK_ROW_STRIDE,
                    TRACK_ROW_H,
                    visible_h,
                );
            }
            (ScreenId::Lyrics, FocusZone::LyricsLine(idx)) => {
                self.target_scroll_y = (idx as f32 * LYRICS_ROW_STRIDE - 180.0).max(0.0);
            }
            (ScreenId::Search, FocusZone::SearchFilter(_)) => {
                self.target_scroll_y = 0.0;
            }
            (ScreenId::Search, FocusZone::SearchResult(idx)) => {
                let visible_h = (limit_y - SEARCH_LIST_TOP).max(SEARCH_ROW_H);
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    idx as f32 * SEARCH_ROW_STRIDE,
                    SEARCH_ROW_H,
                    visible_h,
                );
            }
            (ScreenId::Radio, FocusZone::RadioAction(_)) => {
                self.target_scroll_y = 0.0;
            }
            (ScreenId::Radio, FocusZone::RadioTrack(idx)) => {
                let visible_h = (limit_y - RADIO_LIST_TOP).max(TRACK_ROW_H);
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    idx as f32 * TRACK_ROW_STRIDE,
                    TRACK_ROW_H,
                    visible_h,
                );
            }
            (ScreenId::ArtistDetail, FocusZone::ArtistAction(_)) => {
                self.target_scroll_y = 0.0;
            }
            (ScreenId::ArtistDetail, FocusZone::ArtistTrack(idx)) => {
                let visible_h = (limit_y - ARTIST_BODY_TOP).max(TRACK_ROW_H);
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    32.0 + idx as f32 * TRACK_ROW_STRIDE,
                    TRACK_ROW_H,
                    visible_h,
                );
            }
            (ScreenId::ArtistDetail, FocusZone::ArtistFilter(_)) => {
                let visible_h = (limit_y - ARTIST_BODY_TOP).max(TRACK_ROW_H);
                let (discog_y, _, _, _) = self.artist_section_offsets();
                scroll_item_into_view(&mut self.target_scroll_y, discog_y, 44.0, visible_h);
            }
            (ScreenId::ArtistDetail, FocusZone::ArtistRelease(idx)) => {
                let visible_h = (limit_y - ARTIST_BODY_TOP).max(ARTIST_CARD_H);
                let (_, releases_y, _, _) = self.artist_section_offsets();
                let row = idx / 5;
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    releases_y + row as f32 * ARTIST_CARD_ROW_STEP,
                    ARTIST_CARD_H,
                    visible_h,
                );
            }
            (ScreenId::ArtistDetail, FocusZone::ArtistRelated(_)) => {
                let visible_h = (limit_y - ARTIST_BODY_TOP).max(ARTIST_RELATED_H);
                let (_, _, related_y, _) = self.artist_section_offsets();
                scroll_item_into_view(
                    &mut self.target_scroll_y,
                    related_y + 34.0,
                    ARTIST_RELATED_H,
                    visible_h,
                );
            }
            _ => {}
        }
    }

    fn focus_rail(&mut self) {
        let idx = self.screen.rail_index().unwrap_or(0);
        self.focus = FocusZone::Rail(idx);
    }

    /// Processes a remote/pointer/wheel event and returns zero or more `UiAction`s.
    pub fn handle_event(&mut self, event: PlatformEvent) -> Vec<UiAction> {
        let mut actions = Vec::new();
        let _ = self.handle_event_into(event, &mut actions);
        actions
    }

    /// Processes a remote/pointer/wheel event, writing any emitted `UiAction`s into `actions`
    /// (clearing the caller's reusable buffer first for zero heap allocations).
    /// Returns `true` iff visible UI state changed or at least one action was emitted.
    pub fn handle_event_into(
        &mut self,
        event: PlatformEvent,
        actions: &mut Vec<UiAction>,
    ) -> bool {
        actions.clear();
        let prev_screen = self.screen;
        let prev_focus = self.focus;
        let prev_scroll = self.scroll_y;
        let prev_target_scroll = self.target_scroll_y;
        let prev_lyrics_sync = self.lyrics_auto_sync;
        let prev_lyrics_idx = self.lyrics_active_index;
        let prev_lib_tab = self.library_tab;
        let prev_search_filter = self.search_filter;
        let prev_search_kb_ru = self.search_kb_ru;
        let prev_search_len = self.search_query.len();
        let prev_playing = self.playback.is_playing;
        let prev_shuffle = self.playback.shuffle;
        let prev_repeat = self.playback.repeat;
        let prev_progress = self.playback.progress_ms;
        let prev_jam_guests = self.show_jam_guests;
        let prev_artist_filter = self.artist_detail.discography_filter;
        let prev_artist_follow = self.artist_detail.page.is_following;
        let prev_menu_state = self
            .track_menu
            .as_ref()
            .map(|m| (m.selected_idx, m.picking_playlist, m.playlist_idx, m.is_liked));

        match event {
            PlatformEvent::Quit => {
                actions.push(UiAction::Quit);
            }
            PlatformEvent::Wheel(delta) => {
                if self.track_menu.is_some() {
                    if delta < 0 {
                        self.handle_track_menu_key(RemoteKey::Down, actions);
                    } else if delta > 0 {
                        self.handle_track_menu_key(RemoteKey::Up, actions);
                    }
                } else {
                    if self.screen == ScreenId::Lyrics {
                        self.lyrics_auto_sync = false;
                    }
                    let step = -delta as f32 * 48.0;
                    let max_scroll = self.max_scroll_for_screen();
                    self.target_scroll_y = (self.target_scroll_y + step).clamp(0.0, max_scroll);
                    // Do NOT call `ensure_focus_visible()` after wheel scrolling or it would
                    // immediately reset `target_scroll_y` back to the focused item.
                }
            }
            PlatformEvent::PointerClick { x, y } => {
                self.enter_held_ms = None;
                self.enter_long_triggered = false;
                if self.track_menu.is_some() {
                    self.handle_track_menu_pointer_click(x as f32, y as f32, actions);
                } else {
                    self.handle_pointer_click(x as f32, y as f32, actions);
                }
            }
            PlatformEvent::Key(RemoteKey::Enter) => {
                if self.track_menu.is_some() {
                    self.handle_track_menu_key(RemoteKey::Enter, actions);
                } else if self.focused_track().is_some() {
                    // Defer short-press play until KeyUp(Enter); hold >= 450 ms opens TrackContextMenu
                    self.enter_held_ms = Some(0.0);
                    self.enter_long_triggered = false;
                } else {
                    self.handle_key(RemoteKey::Enter, actions);
                    self.ensure_focus_visible();
                }
            }
            PlatformEvent::KeyRepeat(RemoteKey::Enter) => {
                // Keep long-press hold timer running without firing duplicate Enter
            }
            PlatformEvent::KeyUp(RemoteKey::Enter) => {
                let was_held = self.enter_held_ms.take().is_some();
                let long_fired = self.enter_long_triggered;
                self.enter_long_triggered = false;
                if was_held && !long_fired && self.track_menu.is_none() {
                    self.handle_key(RemoteKey::Enter, actions);
                    self.ensure_focus_visible();
                }
            }
            PlatformEvent::KeyUp(_) => {}
            PlatformEvent::Key(key) | PlatformEvent::KeyRepeat(key) => {
                self.enter_held_ms = None;
                self.enter_long_triggered = false;
                if self.track_menu.is_some() {
                    self.handle_track_menu_key(key, actions);
                } else {
                    self.handle_key(key, actions);
                    self.ensure_focus_visible();
                }
            }
            _ => {}
        }

        if self.focus != prev_focus {
            self.focus_anim = 0.0;
        }
        let cur_menu_state = self
            .track_menu
            .as_ref()
            .map(|m| (m.selected_idx, m.picking_playlist, m.playlist_idx, m.is_liked));
        !actions.is_empty()
            || self.screen != prev_screen
            || self.focus != prev_focus
            || self.scroll_y != prev_scroll
            || self.target_scroll_y != prev_target_scroll
            || self.lyrics_auto_sync != prev_lyrics_sync
            || self.lyrics_active_index != prev_lyrics_idx
            || self.library_tab != prev_lib_tab
            || self.search_filter != prev_search_filter
            || self.search_kb_ru != prev_search_kb_ru
            || self.search_query.len() != prev_search_len
            || self.playback.is_playing != prev_playing
            || self.playback.shuffle != prev_shuffle
            || self.playback.repeat != prev_repeat
            || self.playback.progress_ms != prev_progress
            || self.show_jam_guests != prev_jam_guests
            || self.artist_detail.discography_filter != prev_artist_filter
            || self.artist_detail.page.is_following != prev_artist_follow
            || cur_menu_state != prev_menu_state
    }

    fn handle_pointer_click(&mut self, x: f32, y: f32, actions: &mut Vec<UiAction>) {
        // Click on Left Rail when visible (aligned with render.rs: y = 104.0 + i * 58.0, h = 46.0)
        if self.screen.has_left_rail() && x <= self.rail_width && y >= 104.0 {
            let rel_y = y - 104.0;
            let idx = (rel_y / 58.0).floor() as usize;
            let in_item_y = rel_y - (idx as f32 * 58.0);
            if idx < RAIL_SCREENS.len() && in_item_y <= 46.0 {
                let target = RAIL_SCREENS[idx];
                self.navigate(target);
                actions.push(UiAction::Navigate(target));
                return;
            }
        }
        // Click on Official Spotify TV Top-Right Now-Playing Pill
        if self.screen.has_left_rail()
            && self.playback.track.is_some()
            && x >= crate::theme::TOP_NP_PILL_X
            && x <= crate::theme::TOP_NP_PILL_X + crate::theme::TOP_NP_PILL_W
            && y >= crate::theme::TOP_NP_PILL_Y
            && y <= crate::theme::TOP_NP_PILL_Y + crate::theme::TOP_NP_PILL_H
        {
            self.navigate(ScreenId::NowPlaying);
            actions.push(UiAction::Navigate(ScreenId::NowPlaying));
            return;
        }
        // Click on Lyrics right-side Sync button when manual scroll paused auto-sync
        if self.screen == ScreenId::Lyrics
            && !self.lyrics_auto_sync
            && x >= crate::theme::LYRICS_SYNC_BTN_X
            && x <= crate::theme::LYRICS_SYNC_BTN_X + crate::theme::LYRICS_SYNC_BTN_W
            && y >= crate::theme::LYRICS_SYNC_BTN_Y
            && y <= crate::theme::LYRICS_SYNC_BTN_Y + crate::theme::LYRICS_SYNC_BTN_H
        {
            self.lyrics_auto_sync = true;
            let active = self.active_lyric_index().unwrap_or(0);
            self.lyrics_active_index = Some(active);
            self.focus = FocusZone::LyricsLine(active);
            self.target_scroll_y = (active as f32 * 64.0 - 180.0).max(0.0);
            return;
        }
        // Click directly on any synced lyrics line to seek (Item 10)
        if self.screen == ScreenId::Lyrics
            && !self.lyrics.lines.is_empty()
            && x >= 400.0
            && x <= 1220.0
            && y >= 68.0
            && y <= 664.0
        {
            let idx_f = ((y + self.scroll_y - (LYRICS_LIST_TOP - 10.0)) / LYRICS_ROW_STRIDE).floor();
            if idx_f >= 0.0 {
                let idx = idx_f as usize;
                if let Some(line) = self.lyrics.lines.get(idx) {
                    self.focus = FocusZone::LyricsLine(idx);
                    self.lyrics_active_index = Some(idx);
                    if let Some(ms) = line.start_ms {
                        self.sync_progress(ms, true);
                        self.lyrics_auto_sync = true;
                        self.target_scroll_y = (idx as f32 * 64.0 - 180.0).max(0.0);
                        actions.push(UiAction::SeekMs(ms));
                    }
                    return;
                }
            }
        }
        // Click on NowPlaying top-right "Далее" (Up Next) card -> skip to next track (Item 13)
        if self.screen == ScreenId::NowPlaying
            && !self.queue_up_next.is_empty()
            && x >= 804.0
            && x <= 1184.0
            && y >= 18.0
            && y <= 90.0
        {
            actions.push(UiAction::NextTrack);
            return;
        }
        // Click on CollectionDetail Play FAB (x: 276..=324, y: 122..=170) & Shuffle button (x: 338..=380, y: 125..=167)
        if self.screen == ScreenId::CollectionDetail {
            if x >= 276.0 && x <= 324.0 && y >= 122.0 && y <= 170.0 {
                self.focus = FocusZone::CollectionAction(0);
                if !self.collection_detail.uri.is_empty() {
                    actions.push(UiAction::PlayUri(self.collection_detail.uri.clone()));
                }
                return;
            } else if x >= 338.0 && x <= 380.0 && y >= 125.0 && y <= 167.0 {
                self.focus = FocusZone::CollectionAction(1);
                if !self.collection_detail.uri.is_empty() {
                    actions.push(UiAction::PlayCollectionShuffled(
                        self.collection_detail.uri.clone(),
                    ));
                }
                return;
            }
        }
        // Click on Devices footer buttons (Language / Crossfade / Log Out)
        if self.screen == ScreenId::Devices && y >= 564.0 && y <= 618.0 {
            if x >= (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X) && x <= (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X) + 196.0 {
                self.focus = FocusZone::DeviceFooter(0);
                actions.push(UiAction::ToggleLanguage);
                return;
            } else if x >= (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X) + 206.0 && x <= (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X) + 462.0 {
                self.focus = FocusZone::DeviceFooter(1);
                actions.push(UiAction::CycleCrossfade);
                return;
            } else if x >= (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X) + 472.0 && x <= (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X) + 636.0 {
                self.focus = FocusZone::DeviceFooter(2);
                actions.push(UiAction::Logout);
                return;
            }
        }
        // Click on scrolled track/result rows using the exact shared list_top & stride constants
        let content_left = crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X;
        let limit_y = self.content_bottom_limit();
        if y <= limit_y {
            match self.screen {
                ScreenId::CollectionDetail if x >= content_left && y >= COLLECTION_LIST_TOP => {
                    let rel = y + self.scroll_y - COLLECTION_LIST_TOP;
                    let idx = (rel / TRACK_ROW_STRIDE).floor() as usize;
                    if rel - idx as f32 * TRACK_ROW_STRIDE <= TRACK_ROW_H {
                        if let Some(tr) = self.collection_detail.tracks.get(idx) {
                            self.focus = FocusZone::CollectionTrack(idx);
                            actions.push(UiAction::PlayUri(tr.uri.clone()));
                            return;
                        }
                    }
                }
                ScreenId::Library if x >= content_left && y >= 82.0 && y <= 126.0 => {
                    let s = spotirust_core::i18n::strings(self.ui_lang);
                    let tabs: [(LibraryTab, &str); 5] = [
                        (LibraryTab::Playlists, s.library_playlists),
                        (LibraryTab::LikedSongs, s.library_liked_songs),
                        (LibraryTab::Albums, s.library_albums),
                        (LibraryTab::Artists, s.library_artists),
                        (LibraryTab::Podcasts, s.library_podcasts),
                    ];
                    let mut tx = content_left;
                    for (i, &(tab, label)) in tabs.iter().enumerate() {
                        let bold = self.library_tab == tab || self.focus == FocusZone::LibraryTab(i);
                        let tw = (crate::render::measure_text_width(label, 15.5, bold) + 36.0)
                            .clamp(102.0, 210.0);
                        if x >= tx && x <= tx + tw {
                            self.library_tab = tab;
                            self.focus = FocusZone::LibraryTab(i);
                            self.scroll_y = 0.0;
                            self.target_scroll_y = 0.0;
                            return;
                        }
                        tx += tw + 12.0;
                    }
                }
                ScreenId::Library
                    if self.library_tab == LibraryTab::LikedSongs
                        && x >= content_left
                        && y >= LIKED_LIST_TOP =>
                {
                    let rel = y + self.scroll_y - LIKED_LIST_TOP;
                    let idx = (rel / TRACK_ROW_STRIDE).floor() as usize;
                    if rel - idx as f32 * TRACK_ROW_STRIDE <= TRACK_ROW_H {
                        if let Some(tr) = self.liked_tracks.get(idx) {
                            self.focus = FocusZone::LibraryItem(idx);
                            actions.push(UiAction::PlayUri(tr.uri.clone()));
                            return;
                        }
                    }
                }
                ScreenId::Library
                    if self.library_tab != LibraryTab::LikedSongs
                        && x >= content_left
                        && y >= LIB_GRID_TOP =>
                {
                    let art_sz = 204.0;
                    let gap_x = 30.5;
                    let col_step = art_sz + gap_x;
                    let rel_x = x - content_left;
                    let col = (rel_x / col_step).floor() as usize;
                    let in_col_x = rel_x - col as f32 * col_step;
                    let rel_y = y + self.scroll_y - LIB_GRID_TOP;
                    let row = (rel_y / LIB_GRID_ROW_STEP).floor() as usize;
                    let in_row_y = rel_y - row as f32 * LIB_GRID_ROW_STEP;
                    if col < 5 && in_col_x <= art_sz && in_row_y <= LIB_GRID_CARD_H {
                        let idx = row * 5 + col;
                        if idx < self.library_item_count() {
                            self.focus = FocusZone::LibraryItem(idx);
                            self.activate_library_item(idx, actions);
                            return;
                        }
                    }
                }
                ScreenId::Queue if x >= content_left && y >= QUEUE_LIST_TOP => {
                    let rel = y + self.scroll_y - QUEUE_LIST_TOP;
                    let idx = (rel / TRACK_ROW_STRIDE).floor() as usize;
                    if rel - idx as f32 * TRACK_ROW_STRIDE <= TRACK_ROW_H
                        && idx < self.queue_up_next.len()
                    {
                        self.focus = FocusZone::QueueTrack(idx);
                        actions.push(UiAction::JumpToQueueIndex(idx));
                        return;
                    }
                }
                ScreenId::Search if x >= content_left + 454.0 && y >= 94.0 && y <= 128.0 => {
                    let filter_labels: [(SearchFilter, &str); 5] = match self.ui_lang {
                        spotirust_core::i18n::Lang::Ru => [
                            (SearchFilter::All, "Все"),
                            (SearchFilter::Tracks, "Треки"),
                            (SearchFilter::Playlists, "Плейлисты"),
                            (SearchFilter::Albums, "Альбомы"),
                            (SearchFilter::Artists, "Исполнители"),
                        ],
                        spotirust_core::i18n::Lang::En => [
                            (SearchFilter::All, "All"),
                            (SearchFilter::Tracks, "Tracks"),
                            (SearchFilter::Playlists, "Playlists"),
                            (SearchFilter::Albums, "Albums"),
                            (SearchFilter::Artists, "Artists"),
                        ],
                    };
                    let mut fx = content_left + 454.0;
                    for (i, &(filt, lbl)) in filter_labels.iter().enumerate() {
                        let fw = (crate::render::measure_text_width(lbl, 14.0, true) + 34.0)
                            .clamp(62.0, 140.0);
                        if x >= fx && x <= fx + fw {
                            self.search_filter = filt;
                            self.focus = FocusZone::SearchFilter(i);
                            self.scroll_y = 0.0;
                            self.target_scroll_y = 0.0;
                            return;
                        }
                        fx += fw + 10.0;
                    }
                }
                ScreenId::Search if x >= content_left + 454.0 && y >= SEARCH_LIST_TOP => {
                    let rel = y + self.scroll_y - SEARCH_LIST_TOP;
                    let idx = (rel / SEARCH_ROW_STRIDE).floor() as usize;
                    if rel - idx as f32 * SEARCH_ROW_STRIDE <= SEARCH_ROW_H
                        && idx < self.resolved_search_item_count()
                    {
                        self.focus = FocusZone::SearchResult(idx);
                        if let Some(item) = self.search_item_at(idx) {
                            if item.kind == ContentKind::Artist
                                || Self::extract_artist_id(&item.uri).is_some()
                            {
                                let artist_id = Self::extract_artist_id(&item.uri)
                                    .unwrap_or(&item.uri)
                                    .to_string();
                                self.open_artist(
                                    artist_id.clone(),
                                    item.title.clone(),
                                    item.image_url.clone(),
                                );
                                actions.push(UiAction::OpenArtist {
                                    artist_id,
                                    name: item.title,
                                    image_url: item.image_url,
                                });
                            } else if item.kind == ContentKind::Track {
                                actions.push(UiAction::PlayUri(item.uri));
                            } else {
                                self.open_collection(
                                    item.uri.clone(),
                                    item.title.clone(),
                                    item.subtitle.clone(),
                                    item.image_url.clone(),
                                    item.kind,
                                );
                                actions.push(UiAction::OpenCollection {
                                    uri: item.uri,
                                    title: item.title,
                                    subtitle: item.subtitle,
                                    image_url: item.image_url,
                                    kind: item.kind,
                                });
                            }
                        }
                        return;
                    }
                }
                ScreenId::Radio if x >= content_left && y >= RADIO_LIST_TOP => {
                    let rel = y + self.scroll_y - RADIO_LIST_TOP;
                    let idx = (rel / TRACK_ROW_STRIDE).floor() as usize;
                    if rel - idx as f32 * TRACK_ROW_STRIDE <= TRACK_ROW_H {
                        if let Some(tr) = self.radio.tracks.get(idx) {
                            self.focus = FocusZone::RadioTrack(idx);
                            actions.push(UiAction::PlayUri(tr.uri.clone()));
                            return;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        // Global media & volume keys
        match key {
            RemoteKey::PlayPause => {
                self.playback.is_playing = !self.playback.is_playing;
                actions.push(UiAction::TogglePlayPause);
                return;
            }
            RemoteKey::Play => {
                self.playback.is_playing = true;
                actions.push(UiAction::Play);
                return;
            }
            RemoteKey::Pause | RemoteKey::Stop => {
                self.playback.is_playing = false;
                actions.push(UiAction::Pause);
                return;
            }
            RemoteKey::FastForward | RemoteKey::NextTrack => {
                actions.push(UiAction::NextTrack);
                return;
            }
            RemoteKey::Rewind | RemoteKey::PrevTrack => {
                actions.push(UiAction::PrevTrack);
                return;
            }
            RemoteKey::VolumeUp => {
                actions.push(UiAction::VolumeDelta(5));
                return;
            }
            RemoteKey::VolumeDown => {
                actions.push(UiAction::VolumeDelta(-5));
                return;
            }
            RemoteKey::Mute => {
                actions.push(UiAction::ToggleMute);
                return;
            }
            // LG Magic Remote color shortcuts (when logged in)
            RemoteKey::Red if self.screen != ScreenId::Login => {
                if let Some(ref mut tr) = self.playback.track {
                    tr.liked = !tr.liked;
                }
                actions.push(UiAction::ToggleLike);
                return;
            }
            RemoteKey::Green if self.screen != ScreenId::Login => {
                self.navigate(ScreenId::Queue);
                actions.push(UiAction::Navigate(ScreenId::Queue));
                return;
            }
            RemoteKey::Yellow if self.screen != ScreenId::Login => {
                self.navigate(ScreenId::Lyrics);
                actions.push(UiAction::Navigate(ScreenId::Lyrics));
                return;
            }
            RemoteKey::Blue if self.screen != ScreenId::Login => {
                self.navigate(ScreenId::Devices);
                actions.push(UiAction::Navigate(ScreenId::Devices));
                return;
            }
            RemoteKey::Digit(d) if self.screen == ScreenId::Search => {
                let ch = char::from(b'0' + (d % 10));
                self.search_query.push(ch);
                let gen = self.search_gen.next();
                self.search_pending = true;
                actions.push(UiAction::SearchQueryChanged {
                    query: self.search_query.clone(),
                    generation: gen,
                });
                return;
            }
            _ => {}
        }

        // Back key: universal, predictable TV escape hatch
        if key == RemoteKey::Back {
            match self.screen {
                ScreenId::Login => return,
                ScreenId::CollectionDetail
                | ScreenId::NowPlaying
                | ScreenId::Lyrics
                | ScreenId::Queue
                | ScreenId::Radio
                | ScreenId::Jam
                | ScreenId::ArtistDetail => {
                    if let Some(prev) = self.go_back() {
                        actions.push(UiAction::Navigate(prev));
                    }
                    return;
                }
                _ => {
                    if matches!(self.focus, FocusZone::Rail(_)) {
                        if self.screen != ScreenId::Home {
                            self.navigate(ScreenId::Home);
                            actions.push(UiAction::Navigate(ScreenId::Home));
                        }
                    } else {
                        self.focus_rail();
                    }
                    return;
                }
            }
        }

        // Left Rail navigation (shared across all browsing screens)
        if let FocusZone::Rail(idx) = self.focus {
            match key {
                RemoteKey::Up => {
                    if idx > 0 {
                        self.focus = FocusZone::Rail(idx - 1);
                    }
                }
                RemoteKey::Down => {
                    if idx + 1 < RAIL_SCREENS.len() {
                        self.focus = FocusZone::Rail(idx + 1);
                    }
                }
                RemoteKey::Right => {
                    self.focus = Self::default_focus_for(self.screen);
                }
                RemoteKey::Enter => {
                    let target = RAIL_SCREENS[idx.min(RAIL_SCREENS.len() - 1)];
                    if target == self.screen {
                        self.focus = Self::default_focus_for(self.screen);
                    } else {
                        self.navigate(target);
                        actions.push(UiAction::Navigate(target));
                    }
                }
                _ => {}
            }
            return;
        }

        // Official Spotify TV Top-Right Now-Playing Pill navigation
        if self.focus == FocusZone::TopNowPlaying {
            match key {
                RemoteKey::Enter => {
                    self.navigate(ScreenId::NowPlaying);
                    actions.push(UiAction::Navigate(ScreenId::NowPlaying));
                }
                RemoteKey::Down | RemoteKey::Left => {
                    self.focus = Self::default_focus_for(self.screen);
                }
                _ => {}
            }
            return;
        }

        // Per-screen 4-way D-pad & Enter handling
        match self.screen {
            ScreenId::Home => self.handle_home_key(key, actions),
            ScreenId::CollectionDetail => self.handle_collection_key(key, actions),
            ScreenId::NowPlaying => self.handle_now_playing_key(key, actions),
            ScreenId::Lyrics => self.handle_lyrics_key(key, actions),
            ScreenId::Queue => self.handle_queue_key(key, actions),
            ScreenId::Library => self.handle_library_key(key, actions),
            ScreenId::Search => self.handle_search_key(key, actions),
            ScreenId::Devices => self.handle_devices_key(key, actions),
            ScreenId::Login => self.handle_login_key(key, actions),
            ScreenId::Radio => self.handle_radio_key(key, actions),
            ScreenId::Jam => self.handle_jam_key(key, actions),
            ScreenId::ArtistDetail => self.handle_artist_key(key, actions),
        }
    }

    fn handle_home_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        match (self.focus, key) {
            (FocusZone::HomeShortcut(idx), RemoteKey::Left) => {
                if idx % 4 == 0 {
                    self.focus_rail();
                } else {
                    self.focus = FocusZone::HomeShortcut(idx - 1);
                }
            }
            (FocusZone::HomeShortcut(idx), RemoteKey::Right) => {
                let shortcut_len = self.home_shortcut_count();
                if idx % 4 < 3 && idx + 1 < shortcut_len {
                    self.focus = FocusZone::HomeShortcut(idx + 1);
                }
            }
            (FocusZone::HomeShortcut(idx), RemoteKey::Up) => {
                if idx >= 4 {
                    self.focus = FocusZone::HomeShortcut(idx - 4);
                } else if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::HomeShortcut(idx), RemoteKey::Down) => {
                let shortcut_len = self.home_shortcut_count();
                if idx < 4 && idx + 4 < shortcut_len {
                    self.focus = FocusZone::HomeShortcut(idx + 4);
                } else {
                    let (shelf_lens, shelf_count) = self.home_shelf_lens();
                    if shelf_count > 0 {
                        let col = (idx % 4).min(shelf_lens[0].saturating_sub(1));
                        self.focus = FocusZone::HomeShelf(0, col);
                    }
                }
            }
            (FocusZone::HomeShortcut(idx), RemoteKey::Enter) => {
                if let Some(card) = self.home_shortcut_at(idx) {
                    self.activate_card(&card, actions);
                }
            }
            (FocusZone::HomeShelf(s_idx, c_idx), RemoteKey::Left) => {
                if c_idx > 0 {
                    self.focus = FocusZone::HomeShelf(s_idx, c_idx - 1);
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::HomeShelf(s_idx, c_idx), RemoteKey::Right) => {
                let (shelf_lens, shelf_count) = self.home_shelf_lens();
                let len = if s_idx < shelf_count {
                    shelf_lens[s_idx]
                } else {
                    0
                };
                if c_idx + 1 < len {
                    self.focus = FocusZone::HomeShelf(s_idx, c_idx + 1);
                }
            }
            (FocusZone::HomeShelf(s_idx, c_idx), RemoteKey::Up) => {
                if s_idx == 0 {
                    let shortcut_len = self.home_shortcut_count();
                    if shortcut_len > 0 {
                        let target = if shortcut_len > 4 {
                            (4 + c_idx.min(3)).min(shortcut_len - 1)
                        } else {
                            c_idx.min(shortcut_len - 1)
                        };
                        self.focus = FocusZone::HomeShortcut(target);
                    }
                } else {
                    let (shelf_lens, shelf_count) = self.home_shelf_lens();
                    let prev_len = if s_idx - 1 < shelf_count {
                        shelf_lens[s_idx - 1].max(1)
                    } else {
                        1
                    };
                    self.focus = FocusZone::HomeShelf(s_idx - 1, c_idx.min(prev_len - 1));
                }
            }
            (FocusZone::HomeShelf(s_idx, c_idx), RemoteKey::Down) => {
                let (shelf_lens, shelf_count) = self.home_shelf_lens();
                if s_idx + 1 < shelf_count {
                    let next_len = shelf_lens[s_idx + 1].max(1);
                    self.focus = FocusZone::HomeShelf(s_idx + 1, c_idx.min(next_len - 1));
                }
            }
            (FocusZone::HomeShelf(s_idx, c_idx), RemoteKey::Enter) => {
                if let Some(card) = self.home_shelf_item_at(s_idx, c_idx) {
                    self.activate_card(&card, actions);
                }
            }
            _ => {}
        }
    }

    fn activate_card(&mut self, card: &ShortcutCard, actions: &mut Vec<UiAction>) {
        if card.uri.is_empty() {
            return;
        }
        match card.kind {
            ContentKind::Playlist | ContentKind::Album => {
                let uri = card.uri.clone();
                let title = card.title.clone();
                let subtitle = card.subtitle.clone();
                let image_url = card.image_url.clone();
                let kind = card.kind;
                self.open_collection(
                    uri.clone(),
                    title.clone(),
                    subtitle.clone(),
                    image_url.clone(),
                    kind,
                );
                actions.push(UiAction::OpenCollection {
                    uri,
                    title,
                    subtitle,
                    image_url,
                    kind,
                });
            }
            ContentKind::LikedSongs => {
                let uri = "spotify:collection:tracks".to_string();
                let title = card.title.clone();
                let subtitle = if card.subtitle.is_empty() {
                    format!("{} tracks", self.liked_tracks.len())
                } else {
                    card.subtitle.clone()
                };
                self.open_collection(
                    uri.clone(),
                    title.clone(),
                    subtitle.clone(),
                    String::new(),
                    ContentKind::Playlist,
                );
                if !self.liked_tracks.is_empty() {
                    self.collection_detail.tracks = self.liked_tracks.clone();
                    self.collection_detail.loading = false;
                }
                actions.push(UiAction::OpenCollection {
                    uri,
                    title,
                    subtitle,
                    image_url: String::new(),
                    kind: ContentKind::Playlist,
                });
            }
            ContentKind::Artist => {
                let artist_id = Self::extract_artist_id(&card.uri)
                    .unwrap_or(&card.id)
                    .to_string();
                self.open_artist(
                    artist_id.clone(),
                    card.title.clone(),
                    card.image_url.clone(),
                );
                actions.push(UiAction::OpenArtist {
                    artist_id,
                    name: card.title.clone(),
                    image_url: card.image_url.clone(),
                });
            }
            _ => {
                if let Some(artist_id) = Self::extract_artist_id(&card.uri) {
                    let aid = artist_id.to_string();
                    self.open_artist(aid.clone(), card.title.clone(), card.image_url.clone());
                    actions.push(UiAction::OpenArtist {
                        artist_id: aid,
                        name: card.title.clone(),
                        image_url: card.image_url.clone(),
                    });
                } else {
                    actions.push(UiAction::PlayUri(card.uri.clone()));
                }
            }
        }
    }

    fn handle_collection_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let track_count = self.collection_detail.tracks.len();
        match (self.focus, key) {
            (FocusZone::CollectionAction(idx), RemoteKey::Left) => {
                if idx > 0 {
                    self.focus = FocusZone::CollectionAction(idx - 1);
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::CollectionAction(idx), RemoteKey::Right) => {
                if idx == 0 {
                    self.focus = FocusZone::CollectionAction(1);
                } else if track_count > 0 {
                    self.focus = FocusZone::CollectionTrack(0);
                }
            }
            (FocusZone::CollectionAction(_), RemoteKey::Up) => {
                if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::CollectionAction(_), RemoteKey::Down) => {
                if track_count > 0 {
                    self.focus = FocusZone::CollectionTrack(0);
                }
            }
            (FocusZone::CollectionAction(0), RemoteKey::Enter) => {
                if !self.collection_detail.uri.is_empty() {
                    actions.push(UiAction::PlayUri(self.collection_detail.uri.clone()));
                } else if let Some(first) = self.collection_detail.tracks.first() {
                    actions.push(UiAction::PlayUri(first.uri.clone()));
                }
            }
            (FocusZone::CollectionAction(1), RemoteKey::Enter) => {
                if !self.collection_detail.uri.is_empty() {
                    actions.push(UiAction::PlayCollectionShuffled(
                        self.collection_detail.uri.clone(),
                    ));
                }
            }
            (FocusZone::CollectionTrack(_idx), RemoteKey::Left) => {
                self.focus_rail();
            }
            (FocusZone::CollectionTrack(idx), RemoteKey::Up) => {
                if idx > 0 {
                    self.focus = FocusZone::CollectionTrack(idx - 1);
                } else {
                    self.focus = FocusZone::CollectionAction(0);
                }
            }
            (FocusZone::CollectionTrack(idx), RemoteKey::Down) => {
                if idx + 1 < track_count {
                    self.focus = FocusZone::CollectionTrack(idx + 1);
                }
            }
            (FocusZone::CollectionTrack(idx), RemoteKey::Enter) => {
                if let Some(tr) = self.collection_detail.tracks.get(idx) {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            _ => {}
        }
    }

    fn handle_now_playing_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        match (self.focus, key) {
            (FocusZone::NowPlayingScrub, RemoteKey::Left) => {
                actions.push(UiAction::SeekRelativeMs(-10_000));
            }
            (FocusZone::NowPlayingScrub, RemoteKey::Right) => {
                actions.push(UiAction::SeekRelativeMs(10_000));
            }
            (FocusZone::NowPlayingScrub, RemoteKey::Down) => {
                self.focus = FocusZone::NowPlayingTransport(2);
            }
            (FocusZone::NowPlayingScrub, RemoteKey::Enter) => {
                self.playback.is_playing = !self.playback.is_playing;
                actions.push(UiAction::TogglePlayPause);
            }
            (FocusZone::NowPlayingTransport(_), RemoteKey::Up)
            | (FocusZone::NowPlayingAction(_), RemoteKey::Up) => {
                self.focus = FocusZone::NowPlayingScrub;
            }
            (FocusZone::NowPlayingTransport(i), RemoteKey::Left) => {
                if i > 0 {
                    self.focus = FocusZone::NowPlayingTransport(i - 1);
                } else {
                    self.focus = FocusZone::NowPlayingAction(0); // Like
                }
            }
            (FocusZone::NowPlayingTransport(i), RemoteKey::Right) => {
                if i < 4 {
                    self.focus = FocusZone::NowPlayingTransport(i + 1);
                } else {
                    self.focus = FocusZone::NowPlayingAction(1); // Lyrics
                }
            }
            (FocusZone::NowPlayingTransport(i), RemoteKey::Down) => {
                self.focus = FocusZone::NowPlayingAction(i.min(3));
            }
            (FocusZone::NowPlayingTransport(0), RemoteKey::Enter) => {
                self.playback.shuffle = !self.playback.shuffle;
                actions.push(UiAction::ToggleShuffle);
            }
            (FocusZone::NowPlayingTransport(1), RemoteKey::Enter) => {
                actions.push(UiAction::PrevTrack);
            }
            (FocusZone::NowPlayingTransport(2), RemoteKey::Enter) => {
                self.playback.is_playing = !self.playback.is_playing;
                actions.push(UiAction::TogglePlayPause);
            }
            (FocusZone::NowPlayingTransport(3), RemoteKey::Enter) => {
                actions.push(UiAction::NextTrack);
            }
            (FocusZone::NowPlayingTransport(4), RemoteKey::Enter) => {
                self.playback.repeat = match self.playback.repeat {
                    RepeatMode::Off => RepeatMode::Context,
                    RepeatMode::Context => RepeatMode::Track,
                    RepeatMode::Track => RepeatMode::Off,
                };
                actions.push(UiAction::CycleRepeat);
            }
            (FocusZone::NowPlayingAction(0), RemoteKey::Right) => {
                self.focus = FocusZone::NowPlayingTransport(0);
            }
            (FocusZone::NowPlayingAction(1), RemoteKey::Left) => {
                self.focus = FocusZone::NowPlayingTransport(4);
            }
            (FocusZone::NowPlayingAction(i), RemoteKey::Left) => {
                if i > 1 {
                    self.focus = FocusZone::NowPlayingAction(i - 1);
                }
            }
            (FocusZone::NowPlayingAction(i), RemoteKey::Right) => {
                if i < 3 {
                    self.focus = FocusZone::NowPlayingAction(i + 1);
                }
            }

            (FocusZone::NowPlayingAction(0), RemoteKey::Enter) => {
                if let Some(ref mut tr) = self.playback.track {
                    tr.liked = !tr.liked;
                }
                actions.push(UiAction::ToggleLike);
            }
            (FocusZone::NowPlayingAction(1), RemoteKey::Enter) => {
                self.navigate(ScreenId::Lyrics);
                actions.push(UiAction::Navigate(ScreenId::Lyrics));
            }
            (FocusZone::NowPlayingAction(2), RemoteKey::Enter) => {
                self.navigate(ScreenId::Queue);
                actions.push(UiAction::Navigate(ScreenId::Queue));
            }
            (FocusZone::NowPlayingAction(3), RemoteKey::Enter) => {
                self.navigate(ScreenId::Devices);
                actions.push(UiAction::Navigate(ScreenId::Devices));
            }
            _ => {}
        }
    }

    fn handle_lyrics_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let len = self.lyrics.lines.len();
        if len == 0 {
            return;
        }
        match (self.focus, key) {
            (FocusZone::LyricsSyncButton, RemoteKey::Left) => {
                let target = self
                    .lyrics_active_index
                    .or_else(|| self.active_lyric_index())
                    .unwrap_or(0)
                    .min(len.saturating_sub(1));
                self.focus = FocusZone::LyricsLine(target);
            }
            (FocusZone::LyricsSyncButton, RemoteKey::Enter) => {
                self.lyrics_auto_sync = true;
                let active = self.active_lyric_index().unwrap_or(0).min(len.saturating_sub(1));
                self.lyrics_active_index = Some(active);
                self.focus = FocusZone::LyricsLine(active);
                self.target_scroll_y = (active as f32 * 64.0 - 180.0).max(0.0);
            }
            (FocusZone::LyricsLine(idx), RemoteKey::Up) => {
                self.lyrics_auto_sync = false;
                if idx > 0 {
                    let next = idx - 1;
                    self.lyrics_active_index = Some(next);
                    self.focus = FocusZone::LyricsLine(next);
                }
            }
            (FocusZone::LyricsLine(idx), RemoteKey::Down) => {
                self.lyrics_auto_sync = false;
                if idx + 1 < len {
                    let next = idx + 1;
                    self.lyrics_active_index = Some(next);
                    self.focus = FocusZone::LyricsLine(next);
                }
            }
            (FocusZone::LyricsLine(idx), RemoteKey::Enter) => {
                if let Some(ms) = self.lyrics.lines.get(idx).and_then(|l| l.start_ms) {
                    self.sync_progress(ms, true);
                    self.lyrics_auto_sync = true;
                    self.lyrics_active_index = Some(idx);
                    self.target_scroll_y = (idx as f32 * 64.0 - 180.0).max(0.0);
                    actions.push(UiAction::SeekMs(ms));
                }
            }
            (FocusZone::LyricsLine(_), RemoteKey::Right) if !self.lyrics_auto_sync => {
                self.focus = FocusZone::LyricsSyncButton;
            }
            _ => {}
        }
    }

    fn handle_queue_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let len = self.queue_up_next.len();
        let idx = match self.focus {
            FocusZone::QueueTrack(i) => i,
            _ => 0,
        };
        match key {
            RemoteKey::Left => self.focus_rail(),
            RemoteKey::Up if idx > 0 => self.focus = FocusZone::QueueTrack(idx - 1),
            RemoteKey::Up if idx == 0 && self.playback.track.is_some() => {
                self.focus = FocusZone::TopNowPlaying;
            }
            RemoteKey::Down if idx + 1 < len => self.focus = FocusZone::QueueTrack(idx + 1),
            RemoteKey::Enter => {
                if idx < self.queue_up_next.len() {
                    actions.push(UiAction::JumpToQueueIndex(idx));
                }
            }
            _ => {}
        }
    }

    fn handle_library_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let count = self.library_item_count();
        let is_list = self.library_tab == LibraryTab::LikedSongs;
        match (self.focus, key) {
            (FocusZone::LibraryTab(t), RemoteKey::Left) => {
                if t > 0 {
                    let next = t - 1;
                    self.library_tab = LibraryTab::ALL[next];
                    self.focus = FocusZone::LibraryTab(next);
                    self.scroll_y = 0.0;
                    self.target_scroll_y = 0.0;
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::LibraryTab(t), RemoteKey::Right) => {
                if t + 1 < LibraryTab::ALL.len() {
                    let next = t + 1;
                    self.library_tab = LibraryTab::ALL[next];
                    self.focus = FocusZone::LibraryTab(next);
                    self.scroll_y = 0.0;
                    self.target_scroll_y = 0.0;
                }
            }
            (FocusZone::LibraryTab(_), RemoteKey::Up) => {
                if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::LibraryTab(_), RemoteKey::Down)
            | (FocusZone::LibraryTab(_), RemoteKey::Enter) => {
                if count > 0 {
                    self.focus = FocusZone::LibraryItem(0);
                }
            }
            (FocusZone::LibraryItem(idx), RemoteKey::Left) => {
                if is_list || idx % 5 == 0 {
                    self.focus_rail();
                } else {
                    self.focus = FocusZone::LibraryItem(idx - 1);
                }
            }
            (FocusZone::LibraryItem(idx), RemoteKey::Right) => {
                if !is_list && idx + 1 < count {
                    self.focus = FocusZone::LibraryItem(idx + 1);
                }
            }
            (FocusZone::LibraryItem(idx), RemoteKey::Up) => {
                if is_list {
                    if idx > 0 {
                        self.focus = FocusZone::LibraryItem(idx - 1);
                    } else {
                        self.focus = FocusZone::LibraryTab(self.library_tab.index());
                    }
                } else if idx >= 5 {
                    self.focus = FocusZone::LibraryItem(idx - 5);
                } else {
                    self.focus = FocusZone::LibraryTab(self.library_tab.index());
                }
            }
            (FocusZone::LibraryItem(idx), RemoteKey::Down) => {
                if is_list {
                    if idx + 1 < count {
                        self.focus = FocusZone::LibraryItem(idx + 1);
                    }
                } else if idx + 5 < count {
                    self.focus = FocusZone::LibraryItem(idx + 5);
                } else if count > 0 && (idx / 5) < (count - 1) / 5 {
                    self.focus = FocusZone::LibraryItem(count - 1);
                }
            }
            (FocusZone::LibraryItem(idx), RemoteKey::Enter) => {
                self.activate_library_item(idx, actions);
            }
            _ => {}
        }
    }

    fn activate_library_item(&mut self, idx: usize, actions: &mut Vec<UiAction>) {
        match self.library_tab {
            LibraryTab::Playlists => {
                if idx == 0 {
                    let uri = "spotify:collection:tracks".to_string();
                    let title = spotirust_core::i18n::strings(self.ui_lang)
                        .library_liked_songs
                        .to_string();
                    let sub = format!("{} tracks", self.liked_tracks.len());
                    self.open_collection(
                        uri.clone(),
                        title.clone(),
                        sub.clone(),
                        String::new(),
                        ContentKind::Playlist,
                    );
                    if !self.liked_tracks.is_empty() {
                        self.collection_detail.tracks = self.liked_tracks.clone();
                        self.collection_detail.loading = false;
                    }
                    actions.push(UiAction::OpenCollection {
                        uri,
                        title,
                        subtitle: sub,
                        image_url: String::new(),
                        kind: ContentKind::Playlist,
                    });
                } else if let Some(pl) = self.playlists.get(idx - 1).cloned() {
                    let img = pl.best_image_url().unwrap_or("").to_string();
                    let sub = format!("{} tracks", pl.total_tracks);
                    self.open_collection(
                        pl.uri.clone(),
                        pl.name.clone(),
                        sub.clone(),
                        img.clone(),
                        ContentKind::Playlist,
                    );
                    actions.push(UiAction::OpenCollection {
                        uri: pl.uri,
                        title: pl.name,
                        subtitle: sub,
                        image_url: img,
                        kind: ContentKind::Playlist,
                    });
                }
            }
            LibraryTab::LikedSongs => {
                if let Some(tr) = self.liked_tracks.get(idx) {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            LibraryTab::Albums => {
                if let Some(al) = self.albums.get(idx).cloned() {
                    let img = al.best_image_url().unwrap_or("").to_string();
                    let sub = al.year().unwrap_or("Album").to_string();
                    self.open_collection(
                        al.uri.clone(),
                        al.name.clone(),
                        sub.clone(),
                        img.clone(),
                        ContentKind::Album,
                    );
                    actions.push(UiAction::OpenCollection {
                        uri: al.uri,
                        title: al.name,
                        subtitle: sub,
                        image_url: img,
                        kind: ContentKind::Album,
                    });
                }
            }
            LibraryTab::Artists => {
                if let Some(ar) = self.artists.get(idx).cloned() {
                    let artist_id = if !ar.id.is_empty() {
                        ar.id
                    } else {
                        Self::extract_artist_id(&ar.uri)
                            .unwrap_or(&ar.uri)
                            .to_string()
                    };
                    self.open_artist(artist_id.clone(), ar.name.clone(), String::new());
                    actions.push(UiAction::OpenArtist {
                        artist_id,
                        name: ar.name,
                        image_url: String::new(),
                    });
                }
            }
            LibraryTab::Podcasts => {
                if let Some(sh) = self.shows.get(idx) {
                    actions.push(UiAction::PlayUri(sh.uri.clone()));
                }
            }
        }
    }

    fn search_row_cols(row: usize) -> usize {
        match row {
            0..=2 => 7,
            3 => 6,  // 5 letters + col 5 EN/RU toggle
            4 => 10, // digits 0..9
            _ => 4,  // SPACE, DEL, CLR, GO
        }
    }

    fn handle_search_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let item_count = self.resolved_search_item_count();
        match (self.focus, key) {
            (FocusZone::SearchKey(r, c), RemoteKey::Left) => {
                if c > 0 {
                    self.focus = FocusZone::SearchKey(r, c - 1);
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::SearchKey(r, c), RemoteKey::Right) => {
                let cols = Self::search_row_cols(r);
                if c + 1 < cols {
                    self.focus = FocusZone::SearchKey(r, c + 1);
                } else if item_count > 0 {
                    self.focus = FocusZone::SearchResult(0);
                } else {
                    self.focus = FocusZone::SearchFilter(self.search_filter.index());
                }
            }
            (FocusZone::SearchKey(r, c), RemoteKey::Up) => {
                if r == 0 && self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                } else if r > 0 {
                    let prev_r = r - 1;
                    let max_c = Self::search_row_cols(prev_r) - 1;
                    self.focus = FocusZone::SearchKey(prev_r, c.min(max_c));
                }
            }
            (FocusZone::SearchKey(r, c), RemoteKey::Down) => {
                if r < 5 {
                    let next_r = r + 1;
                    let max_c = Self::search_row_cols(next_r) - 1;
                    self.focus = FocusZone::SearchKey(next_r, c.min(max_c));
                }
            }
            (FocusZone::SearchKey(r, c), RemoteKey::Enter) => {
                let mut changed = false;
                match r {
                    0..=2 => {
                        let row = if self.search_kb_ru {
                            KB_ROWS_RU[r]
                        } else {
                            KB_ROWS_EN[r]
                        };
                        if let Some(ch) = row.get(c) {
                            self.search_query.push_str(ch);
                            changed = true;
                        }
                    }
                    3 => {
                        if c == 5 {
                            self.search_kb_ru = !self.search_kb_ru;
                        } else {
                            let row = if self.search_kb_ru {
                                KB_ROWS_RU[3]
                            } else {
                                KB_ROWS_EN[3]
                            };
                            if let Some(ch) = row.get(c) {
                                self.search_query.push_str(ch);
                                changed = true;
                            }
                        }
                    }
                    4 => {
                        if let Some(d) = KB_DIGITS.get(c) {
                            self.search_query.push_str(d);
                            changed = true;
                        }
                    }
                    _ => match c {
                        0 => {
                            self.search_query.push(' ');
                            changed = true;
                        }
                        1 => {
                            self.search_query.pop();
                            changed = true;
                        }
                        2 => {
                            self.search_query.clear();
                            changed = true;
                        }
                        _ => {
                            changed = true;
                            if item_count > 0 {
                                self.focus = FocusZone::SearchResult(0);
                            }
                        }
                    },
                }
                if changed {
                    let gen = self.search_gen.next();
                    self.search_pending = true;
                    actions.push(UiAction::SearchQueryChanged {
                        query: self.search_query.clone(),
                        generation: gen,
                    });
                }
            }
            (FocusZone::SearchFilter(i), RemoteKey::Left) => {
                if i > 0 {
                    let next = i - 1;
                    self.search_filter = SearchFilter::ALL[next];
                    self.focus = FocusZone::SearchFilter(next);
                    self.scroll_y = 0.0;
                    self.target_scroll_y = 0.0;
                } else {
                    self.focus = FocusZone::SearchKey(0, 6);
                }
            }
            (FocusZone::SearchFilter(i), RemoteKey::Right) => {
                if i + 1 < SearchFilter::ALL.len() {
                    let next = i + 1;
                    self.search_filter = SearchFilter::ALL[next];
                    self.focus = FocusZone::SearchFilter(next);
                    self.scroll_y = 0.0;
                    self.target_scroll_y = 0.0;
                }
            }
            (FocusZone::SearchFilter(_), RemoteKey::Up) => {
                if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::SearchFilter(_), RemoteKey::Down)
            | (FocusZone::SearchFilter(_), RemoteKey::Enter) => {
                if item_count > 0 {
                    self.focus = FocusZone::SearchResult(0);
                }
            }
            (FocusZone::SearchResult(_idx), RemoteKey::Left) => {
                self.focus = FocusZone::SearchKey(0, 6);
            }
            (FocusZone::SearchResult(idx), RemoteKey::Up) => {
                if idx > 0 {
                    self.focus = FocusZone::SearchResult(idx - 1);
                } else {
                    self.focus = FocusZone::SearchFilter(self.search_filter.index());
                }
            }
            (FocusZone::SearchResult(idx), RemoteKey::Down) => {
                if idx + 1 < item_count {
                    self.focus = FocusZone::SearchResult(idx + 1);
                }
            }
            (FocusZone::SearchResult(idx), RemoteKey::Enter) => {
                if let Some(item) = self.search_item_at(idx) {
                    match item.kind {
                        ContentKind::Playlist | ContentKind::Album => {
                            self.open_collection(
                                item.uri.clone(),
                                item.title.clone(),
                                item.subtitle.clone(),
                                item.image_url.clone(),
                                item.kind,
                            );
                            actions.push(UiAction::OpenCollection {
                                uri: item.uri,
                                title: item.title,
                                subtitle: item.subtitle,
                                image_url: item.image_url,
                                kind: item.kind,
                            });
                        }
                        ContentKind::Artist => {
                            let artist_id = Self::extract_artist_id(&item.uri)
                                .unwrap_or(&item.uri)
                                .to_string();
                            self.open_artist(
                                artist_id.clone(),
                                item.title.clone(),
                                item.image_url.clone(),
                            );
                            actions.push(UiAction::OpenArtist {
                                artist_id,
                                name: item.title,
                                image_url: item.image_url,
                            });
                        }
                        _ => {
                            if let Some(artist_id) = Self::extract_artist_id(&item.uri) {
                                let aid = artist_id.to_string();
                                self.open_artist(
                                    aid.clone(),
                                    item.title.clone(),
                                    item.image_url.clone(),
                                );
                                actions.push(UiAction::OpenArtist {
                                    artist_id: aid,
                                    name: item.title,
                                    image_url: item.image_url,
                                });
                            } else {
                                actions.push(UiAction::PlayUri(item.uri));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_devices_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        // Row 0 = LG webOS TV (Native Player); Rows 1..=min(devices.len(), 4) = visible Connect devices
        let total_rows = 1 + self.devices.len().min(4);
        match (self.focus, key) {
            (FocusZone::DeviceRow(_), RemoteKey::Left) => self.focus_rail(),
            (FocusZone::DeviceRow(idx), RemoteKey::Up) => {
                if idx > 0 {
                    self.focus = FocusZone::DeviceRow(idx - 1);
                } else if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::DeviceRow(idx), RemoteKey::Down) => {
                if idx + 1 < total_rows {
                    self.focus = FocusZone::DeviceRow(idx + 1);
                } else {
                    self.focus = FocusZone::DeviceFooter(0);
                }
            }
            (FocusZone::DeviceRow(0), RemoteKey::Enter) => {
                // Transfer to native TV device if present in devices list
                if let Some(native) = self.devices.iter().find(|d| {
                    contains_ascii_ignore_case(&d.name, b"spotirust") || d.kind == "TV"
                }) {
                    actions.push(UiAction::TransferDevice(native.id.clone()));
                } else {
                    actions.push(UiAction::TransferDevice("spotirust-native-tv".to_string()));
                }
            }
            (FocusZone::DeviceRow(idx), RemoteKey::Enter) => {
                if let Some(dev) = self.devices.get(idx - 1) {
                    actions.push(UiAction::TransferDevice(dev.id.clone()));
                }
            }
            (FocusZone::DeviceFooter(0), RemoteKey::Left) => self.focus_rail(),
            (FocusZone::DeviceFooter(1), RemoteKey::Left) => {
                self.focus = FocusZone::DeviceFooter(0);
            }
            (FocusZone::DeviceFooter(2), RemoteKey::Left) => {
                self.focus = FocusZone::DeviceFooter(1);
            }
            (FocusZone::DeviceFooter(0), RemoteKey::Right) => {
                self.focus = FocusZone::DeviceFooter(1);
            }
            (FocusZone::DeviceFooter(1), RemoteKey::Right) => {
                self.focus = FocusZone::DeviceFooter(2);
            }
            (FocusZone::DeviceFooter(_), RemoteKey::Up) => {
                self.focus = FocusZone::DeviceRow(total_rows.saturating_sub(1));
            }
            (FocusZone::DeviceFooter(0), RemoteKey::Enter) => {
                actions.push(UiAction::ToggleLanguage);
            }
            (FocusZone::DeviceFooter(1), RemoteKey::Enter) => {
                actions.push(UiAction::CycleCrossfade);
            }
            (FocusZone::DeviceFooter(2), RemoteKey::Enter) => {
                actions.push(UiAction::Logout);
            }
            _ => {}
        }
    }

    fn handle_login_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        match (self.focus, key) {
            (FocusZone::LoginAction(0), RemoteKey::Right) => {
                self.focus = FocusZone::LoginAction(1);
            }
            (FocusZone::LoginAction(1), RemoteKey::Left) => {
                self.focus = FocusZone::LoginAction(0);
            }
            (FocusZone::LoginAction(0), RemoteKey::Enter) => {
                actions.push(UiAction::RefreshPairing);
            }
            (FocusZone::LoginAction(1), RemoteKey::Enter) => {
                actions.push(UiAction::ToggleLanguage);
            }
            _ => {}
        }
    }

    fn handle_radio_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let len = self.radio.tracks.len();
        match (self.focus, key) {
            (FocusZone::RadioAction(0), RemoteKey::Left) => self.focus_rail(),
            (FocusZone::RadioAction(1), RemoteKey::Left) => {
                self.focus = FocusZone::RadioAction(0);
            }
            (FocusZone::RadioAction(0), RemoteKey::Right) => {
                self.focus = FocusZone::RadioAction(1);
            }
            (FocusZone::RadioAction(_), RemoteKey::Up) => {
                if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::RadioAction(_), RemoteKey::Down) if len > 0 => {
                self.focus = FocusZone::RadioTrack(0);
            }
            (FocusZone::RadioAction(0), RemoteKey::Enter) => {
                if let Some(tr) = self.radio.tracks.first() {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            (FocusZone::RadioAction(1), RemoteKey::Enter) => {
                for tr in self.radio.tracks.iter().take(6) {
                    actions.push(UiAction::QueueUri(tr.uri.clone()));
                }
            }
            (FocusZone::RadioTrack(_), RemoteKey::Left) => self.focus_rail(),
            (FocusZone::RadioTrack(idx), RemoteKey::Up) => {
                if idx > 0 {
                    self.focus = FocusZone::RadioTrack(idx - 1);
                } else {
                    self.focus = FocusZone::RadioAction(0);
                }
            }
            (FocusZone::RadioTrack(idx), RemoteKey::Down) if idx + 1 < len => {
                self.focus = FocusZone::RadioTrack(idx + 1);
            }
            (FocusZone::RadioTrack(idx), RemoteKey::Enter) => {
                if let Some(tr) = self.radio.tracks.get(idx) {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            _ => {}
        }
    }

    fn handle_jam_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        match (self.focus, key) {
            (FocusZone::JamAction(0), RemoteKey::Left) => self.focus_rail(),
            (FocusZone::JamAction(i), RemoteKey::Left) if i > 0 => {
                self.focus = FocusZone::JamAction(i - 1);
            }
            (FocusZone::JamAction(i), RemoteKey::Right) if i < 2 => {
                self.focus = FocusZone::JamAction(i + 1);
            }
            (FocusZone::JamAction(_), RemoteKey::Up) => {
                if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::JamAction(0), RemoteKey::Enter) => {
                if let Some(prev) = self.go_back() {
                    actions.push(UiAction::Navigate(prev));
                }
            }
            (FocusZone::JamAction(1), RemoteKey::Enter) => {
                actions.push(UiAction::EndJam);
            }
            (FocusZone::JamAction(2), RemoteKey::Enter) => {
                self.show_jam_guests = !self.show_jam_guests;
                actions.push(UiAction::ToggleJamGuests);
            }
            _ => {}
        }
    }

    fn handle_artist_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let top_n = self.artist_detail.page.top_tracks.len().min(10);
        let rel_n = self.artist_filtered_release_count();
        let related_n = self.artist_detail.page.related_artists.len().min(5);
        match (self.focus, key) {
            (FocusZone::ArtistAction(idx), RemoteKey::Left) => {
                if idx > 0 {
                    self.focus = FocusZone::ArtistAction(idx - 1);
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::ArtistAction(idx), RemoteKey::Right) => {
                if idx + 1 < 4 {
                    self.focus = FocusZone::ArtistAction(idx + 1);
                }
            }
            (FocusZone::ArtistAction(_), RemoteKey::Up) => {
                if self.playback.track.is_some() {
                    self.focus = FocusZone::TopNowPlaying;
                }
            }
            (FocusZone::ArtistAction(_), RemoteKey::Down) => {
                if top_n > 0 {
                    self.focus = FocusZone::ArtistTrack(0);
                } else {
                    self.focus = FocusZone::ArtistFilter(self.artist_detail.discography_filter.index());
                }
            }
            (FocusZone::ArtistAction(0), RemoteKey::Enter) => {
                actions.push(UiAction::PlayArtistTopTracks {
                    artist_id: self.artist_detail.artist_id.clone(),
                    start_index: 0,
                    shuffle: false,
                });
            }
            (FocusZone::ArtistAction(1), RemoteKey::Enter) => {
                actions.push(UiAction::PlayArtistTopTracks {
                    artist_id: self.artist_detail.artist_id.clone(),
                    start_index: 0,
                    shuffle: true,
                });
            }
            (FocusZone::ArtistAction(2), RemoteKey::Enter) => {
                let currently_following = self.artist_detail.page.is_following;
                self.artist_detail.page.is_following = !currently_following;
                actions.push(UiAction::ToggleFollowArtist {
                    artist_id: self.artist_detail.artist_id.clone(),
                    currently_following,
                });
            }
            (FocusZone::ArtistAction(3), RemoteKey::Enter) => {
                let uri = if !self.artist_detail.page.artist.uri.is_empty() {
                    self.artist_detail.page.artist.uri.clone()
                } else {
                    format!("spotify:artist:{}", self.artist_detail.artist_id)
                };
                actions.push(UiAction::StartRadio(uri));
            }
            (FocusZone::ArtistTrack(_), RemoteKey::Left) => self.focus_rail(),
            (FocusZone::ArtistTrack(idx), RemoteKey::Up) => {
                if idx > 0 {
                    self.focus = FocusZone::ArtistTrack(idx - 1);
                } else {
                    self.focus = FocusZone::ArtistAction(0);
                }
            }
            (FocusZone::ArtistTrack(idx), RemoteKey::Down) => {
                if idx + 1 < top_n {
                    self.focus = FocusZone::ArtistTrack(idx + 1);
                } else {
                    self.focus = FocusZone::ArtistFilter(self.artist_detail.discography_filter.index());
                }
            }
            (FocusZone::ArtistTrack(idx), RemoteKey::Enter) => {
                actions.push(UiAction::PlayArtistTopTracks {
                    artist_id: self.artist_detail.artist_id.clone(),
                    start_index: idx,
                    shuffle: false,
                });
            }
            (FocusZone::ArtistFilter(i), RemoteKey::Left) => {
                if i > 0 {
                    let next = i - 1;
                    self.artist_detail.discography_filter = ArtistDiscographyFilter::ALL[next];
                    self.focus = FocusZone::ArtistFilter(next);
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::ArtistFilter(i), RemoteKey::Right) => {
                if i + 1 < ArtistDiscographyFilter::ALL.len() {
                    let next = i + 1;
                    self.artist_detail.discography_filter = ArtistDiscographyFilter::ALL[next];
                    self.focus = FocusZone::ArtistFilter(next);
                }
            }
            (FocusZone::ArtistFilter(_), RemoteKey::Up) => {
                if top_n > 0 {
                    self.focus = FocusZone::ArtistTrack(top_n - 1);
                } else {
                    self.focus = FocusZone::ArtistAction(0);
                }
            }
            (FocusZone::ArtistFilter(_), RemoteKey::Down)
            | (FocusZone::ArtistFilter(_), RemoteKey::Enter) => {
                if rel_n > 0 {
                    self.focus = FocusZone::ArtistRelease(0);
                } else if related_n > 0 {
                    self.focus = FocusZone::ArtistRelated(0);
                }
            }
            (FocusZone::ArtistRelease(idx), RemoteKey::Left) => {
                if idx % 5 == 0 {
                    self.focus_rail();
                } else {
                    self.focus = FocusZone::ArtistRelease(idx - 1);
                }
            }
            (FocusZone::ArtistRelease(idx), RemoteKey::Right) => {
                if idx + 1 < rel_n {
                    self.focus = FocusZone::ArtistRelease(idx + 1);
                }
            }
            (FocusZone::ArtistRelease(idx), RemoteKey::Up) => {
                if idx >= 5 {
                    self.focus = FocusZone::ArtistRelease(idx - 5);
                } else {
                    self.focus = FocusZone::ArtistFilter(self.artist_detail.discography_filter.index());
                }
            }
            (FocusZone::ArtistRelease(idx), RemoteKey::Down) => {
                if idx + 5 < rel_n {
                    self.focus = FocusZone::ArtistRelease(idx + 5);
                } else if rel_n > 0 && (idx / 5) < (rel_n - 1) / 5 {
                    self.focus = FocusZone::ArtistRelease(rel_n - 1);
                } else if related_n > 0 {
                    self.focus = FocusZone::ArtistRelated((idx % 5).min(related_n - 1));
                }
            }
            (FocusZone::ArtistRelease(idx), RemoteKey::Enter) => {
                if let Some(al) = self.artist_filtered_release_at(idx).cloned() {
                    let img = al.best_image_url().unwrap_or("").to_string();
                    let sub = al.year().unwrap_or("Album").to_string();
                    self.open_collection(
                        al.uri.clone(),
                        al.name.clone(),
                        sub.clone(),
                        img.clone(),
                        ContentKind::Album,
                    );
                    actions.push(UiAction::OpenCollection {
                        uri: al.uri,
                        title: al.name,
                        subtitle: sub,
                        image_url: img,
                        kind: ContentKind::Album,
                    });
                }
            }
            (FocusZone::ArtistRelated(idx), RemoteKey::Left) => {
                if idx > 0 {
                    self.focus = FocusZone::ArtistRelated(idx - 1);
                } else {
                    self.focus_rail();
                }
            }
            (FocusZone::ArtistRelated(idx), RemoteKey::Right) => {
                if idx + 1 < related_n {
                    self.focus = FocusZone::ArtistRelated(idx + 1);
                }
            }
            (FocusZone::ArtistRelated(idx), RemoteKey::Up) => {
                if rel_n > 0 {
                    let last_row_start = ((rel_n - 1) / 5) * 5;
                    self.focus = FocusZone::ArtistRelease((last_row_start + idx).min(rel_n - 1));
                } else {
                    self.focus = FocusZone::ArtistFilter(self.artist_detail.discography_filter.index());
                }
            }
            (FocusZone::ArtistRelated(idx), RemoteKey::Enter) => {
                if let Some(rel) = self.artist_detail.page.related_artists.get(idx).cloned() {
                    let img = rel.best_image_url().unwrap_or("").to_string();
                    self.open_artist(rel.id.clone(), rel.name.clone(), img.clone());
                    actions.push(UiAction::OpenArtist {
                        artist_id: rel.id,
                        name: rel.name,
                        image_url: img,
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_track_menu_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        let Some(menu) = self.track_menu.as_mut() else {
            return;
        };
        if menu.picking_playlist {
            let pl_count = self.playlists.len();
            match key {
                RemoteKey::Up => {
                    if menu.playlist_idx > 0 {
                        menu.playlist_idx -= 1;
                    }
                }
                RemoteKey::Down => {
                    if menu.playlist_idx + 1 < pl_count {
                        menu.playlist_idx += 1;
                    }
                }
                RemoteKey::Back | RemoteKey::Left => {
                    menu.picking_playlist = false;
                }
                RemoteKey::Enter => {
                    let pl_idx = menu.playlist_idx;
                    let return_focus = menu.return_focus;
                    let track_uri = menu.track.uri.clone();
                    if let Some(pl) = self.playlists.get(pl_idx) {
                        actions.push(UiAction::AddTrackToPlaylist {
                            playlist_id: pl.id.clone(),
                            playlist_name: pl.name.clone(),
                            track_uri,
                        });
                    }
                    self.track_menu = None;
                    self.focus = return_focus;
                }
                _ => {}
            }
            return;
        }

        let (items, count) = menu.items();
        match key {
            RemoteKey::Up => {
                if menu.selected_idx > 0 {
                    menu.selected_idx -= 1;
                } else if count > 0 {
                    menu.selected_idx = count - 1;
                }
            }
            RemoteKey::Down => {
                if menu.selected_idx + 1 < count {
                    menu.selected_idx += 1;
                } else {
                    menu.selected_idx = 0;
                }
            }
            RemoteKey::Back | RemoteKey::Left => {
                let return_focus = menu.return_focus;
                self.track_menu = None;
                self.focus = return_focus;
            }
            RemoteKey::Enter => {
                let sel = items[menu.selected_idx.min(count.saturating_sub(1))];
                if sel == TrackMenuItem::AddToPlaylist {
                    if !self.playlists.is_empty() {
                        menu.picking_playlist = true;
                        menu.playlist_idx = 0;
                    }
                    return;
                }
                let menu_owned = self.track_menu.take().unwrap();
                self.focus = menu_owned.return_focus;
                match sel {
                    TrackMenuItem::PlayNext => {
                        actions.push(UiAction::PlayTrackNext(menu_owned.track));
                    }
                    TrackMenuItem::AddToQueue => {
                        actions.push(UiAction::AddTrackToQueue(menu_owned.track));
                    }
                    TrackMenuItem::ToggleLike => {
                        if let Some(ref mut cur) = self.playback.track {
                            if cur.id == menu_owned.track.id {
                                cur.liked = !cur.liked;
                            }
                        }
                        actions.push(UiAction::ToggleLikeTrack(menu_owned.track));
                    }
                    TrackMenuItem::AddToPlaylist => {}
                    TrackMenuItem::RemoveFromPlaylist => {
                        if let Some(playlist_id) = menu_owned.source_playlist_id {
                            actions.push(UiAction::RemoveTrackFromPlaylist {
                                playlist_id,
                                track_uri: menu_owned.track.uri,
                            });
                        }
                    }
                    TrackMenuItem::TrackRadio => {
                        actions.push(UiAction::StartRadio(menu_owned.track.uri));
                    }
                    TrackMenuItem::GoToArtist => {
                        if let Some(ar) = menu_owned.track.artists.first() {
                            let artist_id = if !ar.id.is_empty() {
                                ar.id.clone()
                            } else {
                                Self::extract_artist_id(&ar.uri)
                                    .unwrap_or(&ar.uri)
                                    .to_string()
                            };
                            self.open_artist(artist_id.clone(), ar.name.clone(), String::new());
                            actions.push(UiAction::OpenArtist {
                                artist_id,
                                name: ar.name.clone(),
                                image_url: String::new(),
                            });
                        }
                    }
                    TrackMenuItem::GoToAlbum => {
                        let al = &menu_owned.track.album;
                        let uri = if !al.uri.is_empty() {
                            al.uri.clone()
                        } else if !al.id.is_empty() {
                            format!("spotify:album:{}", al.id)
                        } else {
                            String::new()
                        };
                        if !uri.is_empty() {
                            let img = al.best_image_url().unwrap_or("").to_string();
                            let sub = menu_owned.track.artists_display();
                            self.open_collection(
                                uri,
                                al.name.clone(),
                                sub,
                                img,
                                ContentKind::Album,
                            );
                        }
                        actions.push(UiAction::OpenAlbumFromTrack(menu_owned.track));
                    }
                    TrackMenuItem::Cancel => {}
                }
            }
            _ => {}
        }
    }

    fn handle_track_menu_pointer_click(&mut self, x: f32, y: f32, actions: &mut Vec<UiAction>) {
        // Modal card centered at x=390..890 (w=500), y=92..628
        if x < 390.0 || x > 890.0 || y < 92.0 || y > 628.0 {
            if let Some(menu) = self.track_menu.take() {
                self.focus = menu.return_focus;
            }
            return;
        }
        let row_top = 192.0;
        let row_h = 44.0;
        if y >= row_top {
            let idx = ((y - row_top) / row_h).floor() as usize;
            if let Some(ref mut menu) = self.track_menu {
                if menu.picking_playlist {
                    if idx < self.playlists.len() {
                        menu.playlist_idx = idx;
                        self.handle_track_menu_key(RemoteKey::Enter, actions);
                    }
                } else {
                    let (_, count) = menu.items();
                    if idx < count {
                        menu.selected_idx = idx;
                        self.handle_track_menu_key(RemoteKey::Enter, actions);
                    }
                }
            }
        }
    }

    /// Rich deterministic demo state for offline 1080p PNG rendering & unit tests.
    pub fn demo_for_screen(screen: ScreenId) -> Self {
        let make_track = |id: &str, name: &str, artist: &str, album: &str, ms: u32, liked: bool| Track {
            id: id.into(),
            uri: format!("spotify:track:{}", id),
            name: name.into(),
            artists: vec![ArtistSummary {
                id: format!("ar_{}", id),
                uri: format!("spotify:artist:ar_{}", id),
                name: artist.into(),
            }],
            album: AlbumSummary {
                id: format!("al_{}", id),
                uri: format!("spotify:album:al_{}", id),
                name: album.into(),
                release_date: "2024-05-12".into(),
                total_tracks: 12,
                images: vec![ImageRef {
                    url: format!("https://i.scdn.co/image/demo_{}", id),
                    width: 640,
                    height: 640,
                }],
                artists: Vec::new(),
            },
            duration_ms: ms,
            explicit: false,
            is_playable: true,
            preview_url: None,
            track_number: 1,
            liked,
        };

        let tracks = vec![
            make_track("t1", "American Teenager", "Ethel Cain", "Preacher's Daughter", 258_000, true),
            make_track("t2", "Duality", "Luna Li", "Duality", 218_000, true),
            make_track("t3", "Afterglow", "Luna Li", "Duality", 194_000, false),
            make_track("t4", "Midnight City", "M83", "Hurry Up, We're Dreaming", 243_000, true),
            make_track("t5", "Resonance", "HOME", "Odyssey", 212_000, false),
            make_track("t6", "Nightcall", "Kavinsky", "OutRun", 258_000, true),
        ];

        let playlists = vec![
            PlaylistSummary {
                id: "pl1".into(),
                uri: "spotify:playlist:pl1".into(),
                name: "Late Night Drive".into(),
                description: "Synthwave and midnight cinema vibes".into(),
                owner_name: "Alex".into(),
                total_tracks: 42,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_pl1".into(),
                    width: 300,
                    height: 300,
                }],
                collaborative: false,
            },
            PlaylistSummary {
                id: "pl2".into(),
                uri: "spotify:playlist:pl2".into(),
                name: "Morning Coffee".into(),
                description: "Acoustic indie & warm lo-fi".into(),
                owner_name: "Alex".into(),
                total_tracks: 28,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_pl2".into(),
                    width: 300,
                    height: 300,
                }],
                collaborative: false,
            },
            PlaylistSummary {
                id: "pl3".into(),
                uri: "spotify:playlist:pl3".into(),
                name: "Deep Focus".into(),
                description: "Ambient electronic for flow".into(),
                owner_name: "Spotify".into(),
                total_tracks: 64,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_pl3".into(),
                    width: 300,
                    height: 300,
                }],
                collaborative: false,
            },
            PlaylistSummary {
                id: "pl4".into(),
                uri: "spotify:playlist:pl4".into(),
                name: "Indie Essentials".into(),
                description: "Best indie tracks of the decade".into(),
                owner_name: "Spotify".into(),
                total_tracks: 50,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_pl4".into(),
                    width: 300,
                    height: 300,
                }],
                collaborative: false,
            },
        ];

        let albums = vec![
            AlbumSummary {
                id: "al1".into(),
                uri: "spotify:album:al1".into(),
                name: "Preacher's Daughter".into(),
                release_date: "2022-05-12".into(),
                total_tracks: 13,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_al1".into(),
                    width: 640,
                    height: 640,
                }],
                artists: vec![ArtistSummary {
                    id: "ar1".into(),
                    uri: "spotify:artist:ar1".into(),
                    name: "Ethel Cain".into(),
                }],
            },
            AlbumSummary {
                id: "al2".into(),
                uri: "spotify:album:al2".into(),
                name: "Duality".into(),
                release_date: "2022-03-04".into(),
                total_tracks: 13,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_al2".into(),
                    width: 640,
                    height: 640,
                }],
                artists: vec![ArtistSummary {
                    id: "ar2".into(),
                    uri: "spotify:artist:ar2".into(),
                    name: "Luna Li".into(),
                }],
            },
            AlbumSummary {
                id: "al3".into(),
                uri: "spotify:album:al3".into(),
                name: "Odyssey".into(),
                release_date: "2014-07-01".into(),
                total_tracks: 12,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_al3".into(),
                    width: 640,
                    height: 640,
                }],
                artists: vec![ArtistSummary {
                    id: "ar3".into(),
                    uri: "spotify:artist:ar3".into(),
                    name: "HOME".into(),
                }],
            },
            AlbumSummary {
                id: "al4".into(),
                uri: "spotify:album:al4".into(),
                name: "OutRun".into(),
                release_date: "2013-02-22".into(),
                total_tracks: 13,
                images: vec![ImageRef {
                    url: "https://i.scdn.co/image/demo_al4".into(),
                    width: 640,
                    height: 640,
                }],
                artists: vec![ArtistSummary {
                    id: "ar4".into(),
                    uri: "spotify:artist:ar4".into(),
                    name: "Kavinsky".into(),
                }],
            },
        ];

        let artists = vec![
            ArtistSummary { id: "ar1".into(), uri: "spotify:artist:ar1".into(), name: "Ethel Cain".into() },
            ArtistSummary { id: "ar2".into(), uri: "spotify:artist:ar2".into(), name: "Luna Li".into() },
            ArtistSummary { id: "ar3".into(), uri: "spotify:artist:ar3".into(), name: "M83".into() },
            ArtistSummary { id: "ar4".into(), uri: "spotify:artist:ar4".into(), name: "Kavinsky".into() },
        ];

        let home_shelf_items = vec![
            ShortcutCard {
                id: "s1".into(),
                uri: "spotify:playlist:pl1".into(),
                title: "Late Night Drive".into(),
                subtitle: "42 tracks".into(),
                kind: ContentKind::Playlist,
                image_url: "https://i.scdn.co/image/demo_pl1".into(),
                accent_rgb: [192, 96, 72],
            },
            ShortcutCard {
                id: "s2".into(),
                uri: "spotify:album:al2".into(),
                title: "Duality".into(),
                subtitle: "Luna Li · Album".into(),
                kind: ContentKind::Album,
                image_url: "https://i.scdn.co/image/demo_al2".into(),
                accent_rgb: [88, 156, 212],
            },
            ShortcutCard {
                id: "s3".into(),
                uri: "spotify:playlist:pl3".into(),
                title: "Deep Focus".into(),
                subtitle: "64 tracks".into(),
                kind: ContentKind::Playlist,
                image_url: "https://i.scdn.co/image/demo_pl3".into(),
                accent_rgb: [82, 184, 132],
            },
            ShortcutCard {
                id: "s4".into(),
                uri: "spotify:album:al4".into(),
                title: "OutRun".into(),
                subtitle: "Kavinsky · Album".into(),
                kind: ContentKind::Album,
                image_url: "https://i.scdn.co/image/demo_al4".into(),
                accent_rgb: [176, 92, 188],
            },
            ShortcutCard {
                id: "s5".into(),
                uri: "spotify:album:al3".into(),
                title: "Odyssey".into(),
                subtitle: "HOME · Album".into(),
                kind: ContentKind::Album,
                image_url: "https://i.scdn.co/image/demo_al3".into(),
                accent_rgb: [192, 144, 62],
            },
        ];

        let devices = vec![
            ConnectDevice {
                id: "dev_tv".into(),
                name: "LG webOS TV (SpotiRust)".into(),
                kind: "TV".into(),
                is_active: true,
                volume_percent: 72,
                is_restricted: false,
                is_local_tv: false,
            },
            ConnectDevice {
                id: "dev_phone".into(),
                name: "Pixel 9 Pro".into(),
                kind: "Smartphone".into(),
                is_active: false,
                volume_percent: 55,
                is_restricted: false,
                is_local_tv: false,
            },
            ConnectDevice {
                id: "dev_pc".into(),
                name: "Living Room Speaker".into(),
                kind: "Speaker".into(),
                is_active: false,
                volume_percent: 64,
                is_restricted: false,
                is_local_tv: false,
            },
        ];

        let mut st = Self::new();
        st.screen = screen;
        st.focus = Self::default_focus_for(screen);
        st.user = UserProfile {
            id: "alex".into(),
            display_name: "Alex".into(),
            country: "MD".into(),
            product: "premium".into(),
            avatar_url: String::new(),
        };
        st.home = HomeFeed {
            hero: Some(home_shelf_items[0].clone()),
            shortcuts: home_shelf_items.clone(),
            shelves: vec![HomeShelf {
                id: "recent".into(),
                title: "Recently Played".into(),
                items: home_shelf_items,
            }],
            fetched_epoch_secs: 1,
        };
        st.playback = PlaybackState {
            is_playing: true,
            progress_ms: 86_000,
            shuffle: false,
            repeat: RepeatMode::Context,
            track: Some(tracks[0].clone()),
            device: Some(devices[0].clone()),
            context: None,
                    volume_percent: 65,
            timestamp_ms: 0,
        };
        st.collection_detail = CollectionDetailState {
            uri: playlists[0].uri.clone(),
            title: playlists[0].name.clone(),
            subtitle: "42 tracks · By Alex".into(),
            image_url: playlists[0].best_image_url().unwrap_or("").to_string(),
            kind: ContentKind::Playlist,
            tracks: tracks.clone(),
            loading: false,
        };
        st.lyrics_last_track_id = tracks[0].id.clone();
        st.lyrics = Lyrics {
            track_id: tracks[0].id.clone(),
            source: "LRCLIB".into(),
            synced: true,
            instrumental: false,
            lines: vec![
                LyricLine { start_ms: Some(40_000), text: "Say what you want, but say it like you mean it".into() },
                LyricLine { start_ms: Some(68_000), text: "With your fists for once, a long cold war".into() },
                LyricLine { start_ms: Some(82_000), text: "Jesus, if you're there, why do I feel alone in this room with you?".into() },
                LyricLine { start_ms: Some(106_000), text: "I do it for my daddy and I do it for Dale".into() },
                LyricLine { start_ms: Some(132_000), text: "The neighbor's brother came home in a box".into() },
            ],
        };
        st.queue_up_next = tracks[1..].to_vec();
        st.liked_tracks = tracks.clone();
        st.playlists = playlists.clone();
        st.albums = albums.clone();
        st.artists = artists.clone();
        st.search_query = "LUNA".into();
        st.artist_detail = ArtistDetailState {
            artist_id: "ar1".into(),
            page: ArtistPage {
                artist: ArtistProfile {
                    id: "ar1".into(),
                    uri: "spotify:artist:ar1".into(),
                    name: "Ethel Cain".into(),
                    images: vec![ImageRef {
                        url: "https://i.scdn.co/image/demo_al1".into(),
                        width: 640,
                        height: 640,
                    }],
                    genres: vec!["dream pop".into(), "indie rock".into()],
                    followers: 1_842_300,
                    popularity: 78,
                },
                top_tracks: tracks.clone(),
                albums: albums.clone(),
                singles: vec![albums[1].clone()],
                appears_on: vec![albums[2].clone()],
                related_artists: vec![
                    ArtistProfile {
                        id: "ar2".into(),
                        uri: "spotify:artist:ar2".into(),
                        name: "Luna Li".into(),
                        images: vec![ImageRef {
                            url: "https://i.scdn.co/image/demo_al2".into(),
                            width: 640,
                            height: 640,
                        }],
                        genres: Vec::new(),
                        followers: 420_000,
                        popularity: 64,
                    },
                    ArtistProfile {
                        id: "ar3".into(),
                        uri: "spotify:artist:ar3".into(),
                        name: "M83".into(),
                        images: vec![ImageRef {
                            url: "https://i.scdn.co/image/demo_al3".into(),
                            width: 640,
                            height: 640,
                        }],
                        genres: Vec::new(),
                        followers: 3_120_000,
                        popularity: 75,
                    },
                    ArtistProfile {
                        id: "ar4".into(),
                        uri: "spotify:artist:ar4".into(),
                        name: "Kavinsky".into(),
                        images: vec![ImageRef {
                            url: "https://i.scdn.co/image/demo_al4".into(),
                            width: 640,
                            height: 640,
                        }],
                        genres: Vec::new(),
                        followers: 1_950_000,
                        popularity: 71,
                    },
                ],
                is_following: false,
            },
            loading: false,
            discography_filter: ArtistDiscographyFilter::All,
        };
        st.search_results = SearchResults {
            query: "LUNA".into(),
            tracks: tracks.clone(),
            artists,
            albums,
            playlists,
            shows: Vec::new(),
            total_tracks: 6,
        };
        st.radio = RadioStation {
            seed_uri: tracks[0].uri.clone(),
            title: "American Teenager Radio".into(),
            subtitle: "Based on Ethel Cain".into(),
            image_url: tracks[0].album.best_image_url().unwrap_or("").to_string(),
            tracks,
        };
        st.jam = JamSession {
            session_id: "jam-1".into(),
            host_name: "Alex".into(),
            join_url: "https://spotify.link/jam-spotirust".into(),
            guests: vec![
                JamGuest { id: "g1".into(), display_name: "Alex".into(), is_host: true },
                JamGuest { id: "g2".into(), display_name: "Maya".into(), is_host: false },
            ],
            allow_guest_volume: true,
            active: true,
        };
        st.devices = devices;
        st.login_auth_url = "https://accounts.spotify.com/authorize?client_id=spotirust".into();
        st.login_pairing_url = "http://192.168.1.42:8888/pair".into();
        st.client_id_status = "PKCE Ready · Loopback OK".into();
        st.audio_quality_badge = "Ogg Vorbis 320 kbps · LG TV".into();
        st.connection_status = "LG TV Ready".into();
        st
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_production_state_is_clean() {
        let st = UiState::new();
        assert_eq!(st.screen, ScreenId::Login);
        assert!(st.playback.track.is_none());
        assert!(st.playlists.is_empty());
        assert!(st.home.shelves.is_empty());
        assert!(!st.is_rail_expanded());
    }

    #[test]
    fn test_collapsible_left_rail_and_return_to_content() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        assert_eq!(st.focus, FocusZone::HomeShortcut(0));
        assert!(!st.is_rail_expanded());

        // Left from HomeShortcut(0) opens the Left Rail
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::Rail(0));
        assert!(st.is_rail_expanded());

        // Down moves through 5 clean rail items (Home -> Search -> Library -> NowPlaying -> Devices)
        for expected in 1..5 {
            st.handle_event(PlatformEvent::Key(RemoteKey::Down));
            assert_eq!(st.focus, FocusZone::Rail(expected));
        }
        // Clamped at bottom
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::Rail(4));

        // Enter navigates to Devices
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::Devices);
        assert_eq!(acts, vec![UiAction::Navigate(ScreenId::Devices)]);
        assert!(!st.is_rail_expanded());

        // Left opens rail at index 4 (Devices), Right returns to DeviceRow(0)
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::Rail(4));
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::DeviceRow(0));
    }

    #[test]
    fn test_collection_detail_open_play_shuffle_and_back() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        // Move down through 2x4 grid to Shelf(0, 0) ("Late Night Drive")
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::HomeShortcut(4));
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::HomeShelf(0, 0));

        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::CollectionDetail);
        assert_eq!(st.focus, FocusZone::CollectionAction(0));
        assert!(matches!(
            acts.first(),
            Some(UiAction::OpenCollection { uri, kind: ContentKind::Playlist, .. })
                if uri == "spotify:playlist:pl1"
        ));

        // Populate tracks and verify Play All, Shuffle, Track Play, and Back
        let demo_tracks = UiState::demo_for_screen(ScreenId::Home).liked_tracks;
        st.set_collection_tracks("spotify:playlist:pl1", demo_tracks);
        assert!(!st.collection_detail.loading);

        let play_all = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(play_all, vec![UiAction::PlayUri("spotify:playlist:pl1".into())]);

        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::CollectionAction(1));
        let shuf = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(shuf, vec![UiAction::PlayCollectionShuffled("spotify:playlist:pl1".into())]);

        // Down enters track list (short-press Enter fires on KeyUp)
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::CollectionTrack(0));
        let down_tr = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(down_tr.is_empty());
        let play_tr = st.handle_event(PlatformEvent::KeyUp(RemoteKey::Enter));
        assert_eq!(play_tr, vec![UiAction::PlayUri("spotify:track:t1".into())]);

        // Back pops cleanly to Home
        let back = st.handle_event(PlatformEvent::Key(RemoteKey::Back));
        assert_eq!(st.screen, ScreenId::Home);
        assert_eq!(back, vec![UiAction::Navigate(ScreenId::Home)]);
    }

    #[test]
    fn test_now_playing_5_transport_and_4_action_pills() {
        let mut st = UiState::demo_for_screen(ScreenId::NowPlaying);
        assert_eq!(st.focus, FocusZone::NowPlayingTransport(2)); // Play/Pause

        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::NowPlayingTransport(1));
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::NowPlayingTransport(0)); // Shuffle
        let a_shuf = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(a_shuf, vec![UiAction::ToggleShuffle]);

        // Left from Shuffle reaches Like; Right from Repeat reaches Lyrics
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::NowPlayingAction(0)); // Like
        st.focus = FocusZone::NowPlayingTransport(4);
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::NowPlayingAction(1)); // Lyrics
        let a_lyr = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::Lyrics);
        assert_eq!(a_lyr, vec![UiAction::Navigate(ScreenId::Lyrics)]);
    }

    #[test]
    fn test_search_keyboard_en_ru_digits_and_filters() {
        let mut st = UiState::demo_for_screen(ScreenId::Search);
        st.search_query.clear();
        // Type 'A'
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.search_query, "A");
        assert!(matches!(acts.first(), Some(UiAction::SearchQueryChanged { .. })));

        // Toggle EN/RU at row 3, col 5
        st.focus = FocusZone::SearchKey(3, 5);
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(st.search_kb_ru);

        // Type Russian 'А' at (0, 0)
        st.focus = FocusZone::SearchKey(0, 0);
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.search_query, "AА");

        // Digit row (row 4, col 7 -> '7')
        st.focus = FocusZone::SearchKey(4, 7);
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.search_query, "AА7");
    }

    #[test]
    fn test_all_11_screens_4way_dpad_stress_no_panic() {
        let keys = [
            RemoteKey::Left,
            RemoteKey::Right,
            RemoteKey::Up,
            RemoteKey::Down,
            RemoteKey::Right,
            RemoteKey::Down,
            RemoteKey::Down,
            RemoteKey::Left,
            RemoteKey::Left,
            RemoteKey::Up,
            RemoteKey::Enter,
            RemoteKey::Back,
        ];
        for &screen in &ScreenId::ALL {
            let mut st = UiState::demo_for_screen(screen);
            for &k in &keys {
                let _ = st.handle_event(PlatformEvent::Key(k));
                st.tick(0.05);
            }
        }
    }

    #[test]
    fn test_top_now_playing_pill_up_enter_and_scrub() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        assert_eq!(st.focus, FocusZone::HomeShortcut(0));

        // Up from top row focuses TopNowPlaying pill
        st.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st.focus, FocusZone::TopNowPlaying);

        // Down returns to HomeShortcut(0)
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::HomeShortcut(0));

        // Up -> Enter opens full-screen NowPlaying
        st.handle_event(PlatformEvent::Key(RemoteKey::Up));
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::NowPlaying);
        assert_eq!(acts, vec![UiAction::Navigate(ScreenId::NowPlaying)]);
        assert_eq!(st.focus, FocusZone::NowPlayingTransport(2));

        // Up enters interactive timeline scrub bar
        st.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st.focus, FocusZone::NowPlayingScrub);
        let seek_fwd = st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(seek_fwd, vec![UiAction::SeekRelativeMs(10_000)]);
        let seek_back = st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(seek_back, vec![UiAction::SeekRelativeMs(-10_000)]);
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::NowPlayingTransport(2));
    }

    #[test]
    fn test_audit_fixes_blue_key_top_np_devices_cap_radio_scroll_and_rail_clicks() {
        // 1. RemoteKey::Blue navigates to ScreenId::Devices
        let mut st = UiState::demo_for_screen(ScreenId::NowPlaying);
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Blue));
        assert_eq!(st.screen, ScreenId::Devices);
        assert_eq!(acts, vec![UiAction::Navigate(ScreenId::Devices)]);

        // 2. TopNowPlaying reachable via Up from RadioAction, JamAction, and SearchFilter
        let mut st_radio = UiState::demo_for_screen(ScreenId::Radio);
        assert_eq!(st_radio.focus, FocusZone::RadioAction(0));
        st_radio.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st_radio.focus, FocusZone::TopNowPlaying);

        let mut st_jam = UiState::demo_for_screen(ScreenId::Jam);
        assert_eq!(st_jam.focus, FocusZone::JamAction(0));
        st_jam.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st_jam.focus, FocusZone::TopNowPlaying);

        let mut st_search = UiState::demo_for_screen(ScreenId::Search);
        st_search.focus = FocusZone::SearchFilter(2);
        st_search.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st_search.focus, FocusZone::TopNowPlaying);

        // 3. Devices focus capped to 1 + min(devices.len(), 4) = 5 rows (0..=4)
        let mut st_dev = UiState::demo_for_screen(ScreenId::Devices);
        for i in 0..7 {
            st_dev.devices.push(ConnectDevice {
                id: format!("extra_{}", i),
                name: format!("Speaker {}", i),
                kind: "Speaker".into(),
                is_active: false,
                volume_percent: 50,
                is_restricted: false,
                is_local_tv: false,
            });
        }
        st_dev.focus = FocusZone::DeviceRow(4);
        st_dev.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st_dev.focus, FocusZone::DeviceFooter(0));
        st_dev.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st_dev.focus, FocusZone::DeviceRow(4));

        // 4. RadioTrack viewport scrolling keeps track index >= 9 scrolled into view
        let mut st_r = UiState::demo_for_screen(ScreenId::Radio);
        let template = st_r.radio.tracks[0].clone();
        while st_r.radio.tracks.len() < 14 {
            st_r.radio.tracks.push(template.clone());
        }
        st_r.focus = FocusZone::RadioTrack(8);
        st_r.ensure_focus_visible();
        assert_eq!(st_r.target_scroll_y, 0.0);
        st_r.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st_r.focus, FocusZone::RadioTrack(9));
        assert_eq!(st_r.target_scroll_y, 56.0);
        st_r.focus = FocusZone::RadioAction(0);
        st_r.ensure_focus_visible();
        assert_eq!(st_r.target_scroll_y, 0.0);

        // 5. Left rail pointer click hit-testing aligned to y = 104 + i * 58, h = 46
        let mut st_ptr = UiState::demo_for_screen(ScreenId::Home);
        // Click on item 4 (Devices): y = 104 + 4 * 58 = 336..=382
        let nav_dev = st_ptr.handle_event(PlatformEvent::PointerClick { x: 38, y: 350 });
        assert_eq!(st_ptr.screen, ScreenId::Devices);
        assert_eq!(nav_dev, vec![UiAction::Navigate(ScreenId::Devices)]);
        // Click in the 12px gap between item 0 (104..=150) and item 1 (162..=208): y = 156 -> no nav
        let no_nav = st_ptr.handle_event(PlatformEvent::PointerClick { x: 38, y: 156 });
        assert!(no_nav.is_empty());
        assert_eq!(st_ptr.screen, ScreenId::Devices);
    }

    #[test]
    fn test_lyrics_auto_sync_manual_pause_and_sync_button_resume() {
        let mut st = UiState::demo_for_screen(ScreenId::Lyrics);
        assert!(st.lyrics_auto_sync);

        // Progress at 86_000ms -> line index 2 (start_ms = 82_000)
        st.playback.progress_ms = 86_000;
        st.tick(0.05);
        assert_eq!(st.lyrics_active_index, Some(2));
        assert_eq!(st.focus, FocusZone::LyricsLine(2));

        // Advance playback to 110_000ms -> line index 3 (start_ms = 106_000)
        st.playback.progress_ms = 110_000;
        st.tick(0.05);
        assert_eq!(st.lyrics_active_index, Some(3));
        assert_eq!(st.focus, FocusZone::LyricsLine(3));

        // Manual Up pauses auto-sync and moves to line 2
        st.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert!(!st.lyrics_auto_sync);
        assert_eq!(st.focus, FocusZone::LyricsLine(2));

        // Advancing playback while paused does NOT hijack focus
        st.playback.progress_ms = 140_000; // line 4 (132_000)
        st.tick(0.05);
        assert_eq!(st.focus, FocusZone::LyricsLine(2));

        // Right moves focus to the right-side Sync button
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::LyricsSyncButton);

        // Enter re-enables auto-sync and immediately snaps to active line 4
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(st.lyrics_auto_sync);
        assert_eq!(st.lyrics_active_index, Some(4));
        assert_eq!(st.focus, FocusZone::LyricsLine(4));
    }

    #[test]
    fn test_home_liked_songs_opens_collection_detail_and_library_tab_isolation() {
        // Home Liked Songs shortcut (index 0 in demo_for_screen) opens CollectionDetail directly
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        assert_eq!(st.focus, FocusZone::HomeShortcut(0));
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::CollectionDetail);
        assert_eq!(st.collection_detail.uri, "spotify:collection:tracks");
        assert!(!st.collection_detail.tracks.is_empty());
        assert!(matches!(
            acts.first(),
            Some(UiAction::OpenCollection { uri, kind: ContentKind::Playlist, .. })
                if uri == "spotify:collection:tracks"
        ));

        // Library starts on Playlists tab (tab 0) with Liked Songs hero card at index 0
        let mut st_lib = UiState::demo_for_screen(ScreenId::Library);
        assert_eq!(st_lib.library_tab, LibraryTab::Playlists);
        assert_eq!(st_lib.focus, FocusZone::LibraryTab(0));
        assert_eq!(st_lib.library_item_count(), 1 + st_lib.playlists.len());

        // Down -> Enter on Playlists item 0 (Liked Songs hero card) opens CollectionDetail
        st_lib.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st_lib.focus, FocusZone::LibraryItem(0));
        let hero_acts = st_lib.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st_lib.screen, ScreenId::CollectionDetail);
        assert!(matches!(
            hero_acts.first(),
            Some(UiAction::OpenCollection { uri, .. }) if uri == "spotify:collection:tracks"
        ));

        // Tab switching resets scroll and isolates each category cleanly
        let mut st_tabs = UiState::demo_for_screen(ScreenId::Library);
        st_tabs.scroll_y = 120.0;
        st_tabs.target_scroll_y = 120.0;
        st_tabs.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st_tabs.library_tab, LibraryTab::LikedSongs);
        assert_eq!(st_tabs.focus, FocusZone::LibraryTab(1));
        assert_eq!(st_tabs.scroll_y, 0.0);
        assert_eq!(st_tabs.library_item_count(), st_tabs.liked_tracks.len());

        // Liked Songs tab short-press Enter (Key + KeyUp) plays the track directly
        st_tabs.handle_event(PlatformEvent::Key(RemoteKey::Down));
        let _ = st_tabs.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        let play_acts = st_tabs.handle_event(PlatformEvent::KeyUp(RemoteKey::Enter));
        assert!(matches!(play_acts.first(), Some(UiAction::PlayUri(_))));
    }

    #[test]
    fn test_zero_alloc_count_helpers_match_resolved_collections() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        assert_eq!(st.home_shortcut_count(), st.resolved_home_shortcuts().len());
        let (lens, count) = st.home_shelf_lens();
        let shelves = st.resolved_home_shelves();
        assert_eq!(count, shelves.len());
        for i in 0..count {
            assert_eq!(lens[i], shelves[i].1.len());
        }

        for filter in SearchFilter::ALL {
            st.search_filter = filter;
            assert_eq!(st.resolved_search_item_count(), st.resolved_search_items().len());
        }
    }

    #[test]
    fn test_tick_changed_reports_idle_once_animations_settle() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        // Sync initial lyric index once
        let _ = st.tick_changed(0.0166);
        assert!(!st.is_animating());
        assert!(!st.tick_changed(0.0166));

        // Open rail -> rail_width animates, then settles to idle
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert!(st.is_animating());
        assert!(st.tick_changed(0.0166));
        for _ in 0..60 {
            let _ = st.tick_changed(0.0166);
        }
        assert!(!st.is_animating());
        assert!(!st.tick_changed(0.0166));

        // Expired status clears once and reports changed=true only on transition
        st.set_status("Hello", 1_000, 500);
        assert!(!st.clear_expired_status_changed(1_200));
        assert!(st.clear_expired_status_changed(1_500));
        assert!(!st.clear_expired_status_changed(1_600));
    }

    #[test]
    fn test_indexed_lookup_helpers_match_full_resolved_lists() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        let shortcuts = st.resolved_home_shortcuts();
        for (i, expected) in shortcuts.iter().enumerate() {
            let got = st.home_shortcut_at(i).expect("shortcut should exist");
            assert_eq!(got.uri, expected.uri);
            assert_eq!(got.title, expected.title);
            assert_eq!(got.subtitle, expected.subtitle);
            assert_eq!(got.kind, expected.kind);
        }
        assert!(st.home_shortcut_at(shortcuts.len()).is_none());

        let shelves = st.resolved_home_shelves();
        for (s_idx, (_, cards)) in shelves.iter().enumerate() {
            for (c_idx, expected) in cards.iter().enumerate() {
                let got = st.home_shelf_item_at(s_idx, c_idx).expect("shelf item should exist");
                assert_eq!(got.uri, expected.uri);
                assert_eq!(got.title, expected.title);
                assert_eq!(got.subtitle, expected.subtitle);
                assert_eq!(got.kind, expected.kind);
            }
            assert!(st.home_shelf_item_at(s_idx, cards.len()).is_none());
        }
        assert!(st.home_shelf_item_at(shelves.len(), 0).is_none());

        for filter in SearchFilter::ALL {
            st.search_filter = filter;
            let items = st.resolved_search_items();
            for (i, expected) in items.iter().enumerate() {
                let got = st.search_item_at(i).expect("search item should exist");
                assert_eq!(got.uri, expected.uri);
                assert_eq!(got.title, expected.title);
                assert_eq!(got.kind, expected.kind);
            }
            assert!(st.search_item_at(items.len()).is_none());
        }
    }

    #[test]
    fn test_wheel_scroll_persists_and_noop_events_report_unchanged() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        let mut actions = Vec::with_capacity(8);

        // Wheel down on Home must NOT be reset to 0.0 by ensure_focus_visible()
        let changed = st.handle_event_into(PlatformEvent::Wheel(-3), &mut actions);
        assert!(changed);
        assert_eq!(st.target_scroll_y, 144.0);
        assert!(actions.is_empty());

        // No-op pointer click in empty area returns changed=false
        let noop = st.handle_event_into(PlatformEvent::PointerClick { x: 640, y: 360 }, &mut actions);
        assert!(!noop);
        assert!(actions.is_empty());

        // Boundary D-pad press (Up on TopNowPlaying) returns changed=false
        st.focus = FocusZone::TopNowPlaying;
        let boundary = st.handle_event_into(PlatformEvent::Key(RemoteKey::Up), &mut actions);
        assert!(!boundary);
    }

    #[test]
    fn test_handle_event_into_clears_buffer_and_fixes_media_keys_and_scrub() {
        let mut st = UiState::demo_for_screen(ScreenId::NowPlaying);
        let mut actions = Vec::with_capacity(8);

        // Repeated calls reuse the same buffer without growing unboundedly
        for _ in 0..32 {
            assert!(st.handle_event_into(PlatformEvent::Key(RemoteKey::PlayPause), &mut actions));
            assert_eq!(actions.len(), 1);
            assert!(st.handle_event_into(PlatformEvent::Key(RemoteKey::NextTrack), &mut actions));
            assert_eq!(actions, vec![UiAction::NextTrack]);
            assert!(st.handle_event_into(PlatformEvent::Key(RemoteKey::PrevTrack), &mut actions));
            assert_eq!(actions, vec![UiAction::PrevTrack]);
        }
        assert_eq!(actions.capacity(), 8);

        // RemoteKey::Red toggles tr.liked consistently with NowPlayingAction(0)
        let was_liked = st.playback.track.as_ref().unwrap().liked;
        st.handle_event_into(PlatformEvent::Key(RemoteKey::Red), &mut actions);
        assert_eq!(actions, vec![UiAction::ToggleLike]);
        assert_eq!(st.playback.track.as_ref().unwrap().liked, !was_liked);

        // NowPlayingScrub emits SeekRelativeMs without premature progress_ms mutation (avoids double-seek)
        st.focus = FocusZone::NowPlayingScrub;
        let prog_before = st.playback.progress_ms;
        st.handle_event_into(PlatformEvent::Key(RemoteKey::Right), &mut actions);
        assert_eq!(actions, vec![UiAction::SeekRelativeMs(10_000)]);
        assert_eq!(st.playback.progress_ms, prog_before);

        // Zero-alloc ASCII case-insensitive substring check
        assert!(contains_ascii_ignore_case("LG webOS TV (SpotiRust)", b"spotirust"));
        assert!(!contains_ascii_ignore_case("Living Room Speaker", b"spotirust"));
    }

    #[test]
    fn test_deep_scroll_focus_integrity_all_screens() {
        let indices = [0usize, 10, 50, 150, 500, 1500, 500, 150, 50, 10, 0];
        let base_track = UiState::demo_for_screen(ScreenId::NowPlaying).playback.track.expect("demo track");

        for with_playback in [false, true] {
            // 1. CollectionDetail
            let mut st = UiState::demo_for_screen(ScreenId::CollectionDetail);
            st.playback.track = if with_playback { Some(base_track.clone()) } else { None };
            st.collection_detail.tracks = vec![base_track.clone(); 1600];
            for &idx in &indices {
                st.focus = FocusZone::CollectionTrack(idx);
                st.ensure_focus_visible();
                let ry = COLLECTION_LIST_TOP + idx as f32 * TRACK_ROW_STRIDE - st.target_scroll_y;
                assert!(ry >= COLLECTION_LIST_TOP, "CollectionDetail idx={idx} ry={ry}");
                assert!(
                    ry + TRACK_ROW_H <= st.content_bottom_limit(),
                    "CollectionDetail idx={idx} bottom={} > limit={}",
                    ry + TRACK_ROW_H,
                    st.content_bottom_limit()
                );
            }

            // 2. Library (LikedSongs)
            let mut st = UiState::demo_for_screen(ScreenId::Library);
            st.playback.track = if with_playback { Some(base_track.clone()) } else { None };
            st.library_tab = LibraryTab::LikedSongs;
            st.liked_tracks = vec![base_track.clone(); 1600];
            for &idx in &indices {
                st.focus = FocusZone::LibraryItem(idx);
                st.ensure_focus_visible();
                let ry = LIKED_LIST_TOP + idx as f32 * TRACK_ROW_STRIDE - st.target_scroll_y;
                assert!(ry >= LIKED_LIST_TOP, "Library(Liked) idx={idx} ry={ry}");
                assert!(
                    ry + TRACK_ROW_H <= st.content_bottom_limit(),
                    "Library(Liked) idx={idx} bottom={}",
                    ry + TRACK_ROW_H
                );
            }

            // 3. Library (Grid - Playlists)
            let mut st = UiState::demo_for_screen(ScreenId::Library);
            st.playback.track = if with_playback { Some(base_track.clone()) } else { None };
            st.library_tab = LibraryTab::Playlists;
            let pl_tmpl = st.playlists[0].clone();
            st.playlists = vec![pl_tmpl; 1600];
            for &idx in &indices {
                st.focus = FocusZone::LibraryItem(idx);
                st.ensure_focus_visible();
                let row = idx / 5;
                let ry = LIB_GRID_TOP + row as f32 * LIB_GRID_ROW_STEP - st.target_scroll_y;
                assert!(ry >= LIB_GRID_TOP, "Library(Grid) idx={idx} ry={ry}");
                assert!(
                    ry + LIB_GRID_CARD_H <= st.content_bottom_limit(),
                    "Library(Grid) idx={idx} bottom={}",
                    ry + LIB_GRID_CARD_H
                );
            }

            // 4. Queue
            let mut st = UiState::demo_for_screen(ScreenId::Queue);
            st.playback.track = if with_playback { Some(base_track.clone()) } else { None };
            st.queue_up_next = vec![base_track.clone(); 1600];
            for &idx in &indices {
                st.focus = FocusZone::QueueTrack(idx);
                st.ensure_focus_visible();
                let ry = QUEUE_LIST_TOP + idx as f32 * TRACK_ROW_STRIDE - st.target_scroll_y;
                assert!(ry >= QUEUE_LIST_TOP, "Queue idx={idx} ry={ry}");
                assert!(
                    ry + TRACK_ROW_H <= st.content_bottom_limit(),
                    "Queue idx={idx} bottom={}",
                    ry + TRACK_ROW_H
                );
            }

            // 5. Search
            let mut st = UiState::demo_for_screen(ScreenId::Search);
            st.playback.track = if with_playback { Some(base_track.clone()) } else { None };
            st.search_filter = SearchFilter::Tracks;
            st.search_results.tracks = vec![base_track.clone(); 1600];
            for &idx in &indices {
                st.focus = FocusZone::SearchResult(idx);
                st.ensure_focus_visible();
                let ry = SEARCH_LIST_TOP + idx as f32 * SEARCH_ROW_STRIDE - st.target_scroll_y;
                assert!(ry >= SEARCH_LIST_TOP, "Search idx={idx} ry={ry}");
                assert!(
                    ry + SEARCH_ROW_H <= st.content_bottom_limit(),
                    "Search idx={idx} bottom={}",
                    ry + SEARCH_ROW_H
                );
            }

            // 6. Radio
            let mut st = UiState::demo_for_screen(ScreenId::Radio);
            st.playback.track = if with_playback { Some(base_track.clone()) } else { None };
            st.radio.tracks = vec![base_track.clone(); 1600];
            for &idx in &indices {
                st.focus = FocusZone::RadioTrack(idx);
                st.ensure_focus_visible();
                let ry = RADIO_LIST_TOP + idx as f32 * TRACK_ROW_STRIDE - st.target_scroll_y;
                assert!(ry >= RADIO_LIST_TOP, "Radio idx={idx} ry={ry}");
                assert!(
                    ry + TRACK_ROW_H <= st.content_bottom_limit(),
                    "Radio idx={idx} bottom={}",
                    ry + TRACK_ROW_H
                );
            }
        }
    }

    #[test]
    fn test_incremental_pagination_preserves_scroll_and_focus() {
        let base_track = UiState::demo_for_screen(ScreenId::NowPlaying).playback.track.expect("demo track");
        let mut st = UiState::demo_for_screen(ScreenId::CollectionDetail);
        st.open_collection(
            "spotify:playlist:big".to_string(),
            "Big Playlist".to_string(),
            "User".to_string(),
            String::new(),
            ContentKind::Playlist,
        );
        st.set_collection_tracks("spotify:playlist:big", vec![base_track.clone(); 100]);
        st.focus = FocusZone::CollectionTrack(75);
        st.ensure_focus_visible();
        st.scroll_y = st.target_scroll_y;
        let saved_scroll = st.scroll_y;
        let saved_target = st.target_scroll_y;

        // Appending page 2 must NOT reset scroll_y, target_scroll_y, or focus
        st.append_collection_tracks("spotify:playlist:big", vec![base_track.clone(); 100], 500);
        assert_eq!(st.collection_detail.tracks.len(), 200);
        assert_eq!(st.collection_total, 500);
        assert_eq!(st.focus, FocusZone::CollectionTrack(75));
        assert_eq!(st.scroll_y, saved_scroll);
        assert_eq!(st.target_scroll_y, saved_target);

        // set_collection_tracks on same collection preserves scroll and clamps focus only if out of bounds
        st.set_collection_tracks("spotify:playlist:big", vec![base_track.clone(); 80]);
        assert_eq!(st.focus, FocusZone::CollectionTrack(75));
        assert_eq!(st.scroll_y, saved_scroll);
        assert_eq!(st.target_scroll_y, saved_target);

        st.set_collection_tracks("spotify:playlist:big", vec![base_track; 50]);
        assert_eq!(st.focus, FocusZone::CollectionTrack(49));
        assert!(st.scroll_y <= st.max_scroll_for_screen());
        let ry49 = COLLECTION_LIST_TOP + 49.0 * TRACK_ROW_STRIDE - st.target_scroll_y;
        assert!(ry49 >= COLLECTION_LIST_TOP && ry49 + TRACK_ROW_H <= st.content_bottom_limit());
    }

    #[test]
    fn test_wheel_scroll_max_clamp_all_screens() {
        let base_track = UiState::demo_for_screen(ScreenId::NowPlaying).playback.track.expect("demo track");
        let mut actions = Vec::new();

        for screen in [
            ScreenId::CollectionDetail,
            ScreenId::Library,
            ScreenId::Queue,
            ScreenId::Search,
            ScreenId::Radio,
            ScreenId::Lyrics,
        ] {
            let mut st = UiState::demo_for_screen(screen);
            st.collection_detail.tracks = vec![base_track.clone(); 20];
            st.liked_tracks = vec![base_track.clone(); 20];
            st.library_tab = LibraryTab::LikedSongs;
            st.queue_up_next = vec![base_track.clone(); 20];
            st.search_filter = SearchFilter::Tracks;
            st.search_results.tracks = vec![base_track.clone(); 20];
            st.radio.tracks = vec![base_track.clone(); 20];

            let expected_max = st.max_scroll_for_screen();
            st.handle_event_into(PlatformEvent::Wheel(-10_000), &mut actions);
            assert_eq!(st.target_scroll_y, expected_max, "screen={screen:?}");
            st.handle_event_into(PlatformEvent::Wheel(10_000), &mut actions);
            assert_eq!(st.target_scroll_y, 0.0, "screen={screen:?}");
        }
    }

    #[test]
    fn test_round2_search_filter_resets_scroll_and_radio_rail_index() {
        let mut st = UiState::demo_for_screen(ScreenId::Search);
        st.scroll_y = 2400.0;
        st.target_scroll_y = 2400.0;
        st.focus = FocusZone::SearchFilter(0);
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.search_filter, SearchFilter::Tracks);
        assert_eq!(st.scroll_y, 0.0);
        assert_eq!(st.target_scroll_y, 0.0);

        st.scroll_y = 1800.0;
        st.target_scroll_y = 1800.0;
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.search_filter, SearchFilter::All);
        assert_eq!(st.scroll_y, 0.0);
        assert_eq!(st.target_scroll_y, 0.0);

        assert_eq!(ScreenId::Radio.rail_index(), None);
        assert_eq!(ScreenId::Devices.rail_index(), Some(4));
    }

    #[test]
    fn test_round2_shrink_collection_and_library_keeps_focus_visible() {
        let base_track = UiState::demo_for_screen(ScreenId::NowPlaying)
            .playback
            .track
            .expect("demo track");

        let mut st = UiState::demo_for_screen(ScreenId::CollectionDetail);
        st.open_collection(
            "spotify:playlist:shrink".to_string(),
            "Shrink".to_string(),
            "User".to_string(),
            String::new(),
            ContentKind::Playlist,
        );
        st.set_collection_tracks("spotify:playlist:shrink", vec![base_track.clone(); 200]);
        st.focus = FocusZone::CollectionTrack(180);
        st.ensure_focus_visible();
        st.scroll_y = st.target_scroll_y;

        st.set_collection_tracks("spotify:playlist:shrink", vec![base_track.clone(); 50]);
        assert_eq!(st.focus, FocusZone::CollectionTrack(49));
        let ry = COLLECTION_LIST_TOP + 49.0 * TRACK_ROW_STRIDE - st.target_scroll_y;
        assert!(ry >= COLLECTION_LIST_TOP, "ry={ry}");
        assert!(ry + TRACK_ROW_H <= st.content_bottom_limit(), "bottom={}", ry + TRACK_ROW_H);

        let mut st_lib = UiState::demo_for_screen(ScreenId::Library);
        st_lib.library_tab = LibraryTab::LikedSongs;
        st_lib.liked_tracks = vec![base_track.clone(); 200];
        st_lib.focus = FocusZone::LibraryItem(190);
        st_lib.ensure_focus_visible();
        st_lib.scroll_y = st_lib.target_scroll_y;
        st_lib.liked_tracks.truncate(30);
        st_lib.clamp_library_focus();
        assert_eq!(st_lib.focus, FocusZone::LibraryItem(29));
        let ry_lib = LIKED_LIST_TOP + 29.0 * TRACK_ROW_STRIDE - st_lib.target_scroll_y;
        assert!(ry_lib >= LIKED_LIST_TOP);
        assert!(ry_lib + TRACK_ROW_H <= st_lib.content_bottom_limit());
    }

    #[test]
    fn test_round2_library_grid_partial_final_row_and_pointer_click() {
        let mut st = UiState::demo_for_screen(ScreenId::Library);
        st.library_tab = LibraryTab::Albums;
        let tmpl = st.albums[0].clone();
        st.albums = (0..12)
            .map(|i| {
                let mut a = tmpl.clone();
                a.uri = format!("spotify:album:a{i}");
                a.name = format!("Album {i}");
                a
            })
            .collect();

        st.focus = FocusZone::LibraryItem(7);
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::LibraryItem(11));

        st.scroll_y = LIB_GRID_ROW_STEP;
        st.target_scroll_y = LIB_GRID_ROW_STEP;
        let click_x = (crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X + 234.5 + 50.0) as i32;
        let click_y = (LIB_GRID_TOP + LIB_GRID_ROW_STEP + 50.0) as i32;
        let actions = st.handle_event(PlatformEvent::PointerClick { x: click_x, y: click_y });
        assert!(
            actions.iter().any(|a| matches!(a, UiAction::OpenCollection { uri, .. } if uri == "spotify:album:a11")),
            "Expected OpenCollection for album 11, got {:?}",
            actions
        );
    }

    #[test]
    fn test_round2_collection_detail_hitboxes_and_queue_jump() {
        let mut st = UiState::demo_for_screen(ScreenId::CollectionDetail);
        let col_uri = st.collection_detail.uri.clone();
        let tr0_uri = st.collection_detail.tracks[0].uri.clone();

        let a_play = st.handle_event(PlatformEvent::PointerClick { x: 298, y: 146 });
        assert_eq!(st.focus, FocusZone::CollectionAction(0));
        assert_eq!(a_play, vec![UiAction::PlayUri(col_uri.clone())]);

        let a_shuf = st.handle_event(PlatformEvent::PointerClick { x: 357, y: 146 });
        assert_eq!(st.focus, FocusZone::CollectionAction(1));
        assert_eq!(a_shuf, vec![UiAction::PlayCollectionShuffled(col_uri)]);

        let a_tr0 = st.handle_event(PlatformEvent::PointerClick { x: 400, y: 228 });
        assert_eq!(st.focus, FocusZone::CollectionTrack(0));
        assert_eq!(a_tr0, vec![UiAction::PlayUri(tr0_uri)]);

        let mut st_q = UiState::demo_for_screen(ScreenId::Queue);
        st_q.focus = FocusZone::QueueTrack(2);
        let _ = st_q.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        let a_enter = st_q.handle_event(PlatformEvent::KeyUp(RemoteKey::Enter));
        assert_eq!(a_enter, vec![UiAction::JumpToQueueIndex(2)]);

        let click_row1_y = (QUEUE_LIST_TOP + TRACK_ROW_STRIDE + 10.0) as i32;
        let a_click = st_q.handle_event(PlatformEvent::PointerClick { x: 300, y: click_row1_y });
        assert_eq!(st_q.focus, FocusZone::QueueTrack(1));
        assert_eq!(a_click, vec![UiAction::JumpToQueueIndex(1)]);
    }

    #[test]
    fn test_round3_pointer_hitboxes_use_ui_lang_not_search_kb_ru() {
        let content_left = crate::theme::RAIL_COLLAPSED_W + crate::theme::CONTENT_PAD_X;

        // Library tabs with ui_lang = Lang::Ru while search_kb_ru = false
        let mut st_lib = UiState::demo_for_screen(ScreenId::Library);
        st_lib.ui_lang = Lang::Ru;
        st_lib.search_kb_ru = false;
        let s_ru = spotirust_core::i18n::strings(Lang::Ru);
        let tw0 = (crate::render::measure_text_width(s_ru.library_playlists, 15.5, true) + 36.0)
            .clamp(102.0, 210.0);
        let tw1 = (crate::render::measure_text_width(s_ru.library_liked_songs, 15.5, false) + 36.0)
            .clamp(102.0, 210.0);
        let tab2_x = (content_left + tw0 + 12.0 + tw1 + 12.0 + 20.0) as i32;
        st_lib.handle_event(PlatformEvent::PointerClick { x: tab2_x, y: 100 });
        assert_eq!(st_lib.library_tab, LibraryTab::Albums);
        assert_eq!(st_lib.focus, FocusZone::LibraryTab(2));

        // Search filter pills with ui_lang = Lang::Ru while search_kb_ru = false
        let mut st_s = UiState::demo_for_screen(ScreenId::Search);
        st_s.ui_lang = Lang::Ru;
        st_s.search_kb_ru = false;
        st_s.scroll_y = 500.0;
        st_s.target_scroll_y = 500.0;
        let fw0 = (crate::render::measure_text_width("Все", 14.0, true) + 34.0).clamp(62.0, 140.0);
        let fw1 = (crate::render::measure_text_width("Треки", 14.0, true) + 34.0).clamp(62.0, 140.0);
        let filt2_x = (content_left + 454.0 + fw0 + 10.0 + fw1 + 10.0 + 20.0) as i32;
        st_s.handle_event(PlatformEvent::PointerClick { x: filt2_x, y: 110 });
        assert_eq!(st_s.search_filter, SearchFilter::Playlists);
        assert_eq!(st_s.scroll_y, 0.0);
        assert_eq!(st_s.target_scroll_y, 0.0);
    }

    #[test]
    fn test_artist_detail_navigation_filters_follow_and_open_from_library_and_search() {
        // Open from Library -> Artists
        let mut st = UiState::demo_for_screen(ScreenId::Library);
        st.library_tab = LibraryTab::Artists;
        st.focus = FocusZone::LibraryItem(0);
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::ArtistDetail);
        assert_eq!(st.focus, FocusZone::ArtistAction(0));
        assert!(matches!(
            acts.first(),
            Some(UiAction::OpenArtist { artist_id, .. }) if artist_id == "ar1"
        ));

        // Open from Search -> Artists
        let mut st_s = UiState::demo_for_screen(ScreenId::Search);
        st_s.search_filter = SearchFilter::Artists;
        st_s.focus = FocusZone::SearchResult(1);
        let s_acts = st_s.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st_s.screen, ScreenId::ArtistDetail);
        assert!(matches!(
            s_acts.first(),
            Some(UiAction::OpenArtist { artist_id, .. }) if artist_id == "ar2"
        ));

        // ArtistDetail actions: Play, Shuffle, Follow, Radio
        let mut st_a = UiState::demo_for_screen(ScreenId::ArtistDetail);
        assert_eq!(ScreenId::ArtistDetail.rail_index(), None);
        assert_eq!(
            st_a.handle_event(PlatformEvent::Key(RemoteKey::Enter)),
            vec![UiAction::PlayArtistTopTracks {
                artist_id: "ar1".into(),
                start_index: 0,
                shuffle: false
            }]
        );
        st_a.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st_a.focus, FocusZone::ArtistAction(1));
        assert_eq!(
            st_a.handle_event(PlatformEvent::Key(RemoteKey::Enter)),
            vec![UiAction::PlayArtistTopTracks {
                artist_id: "ar1".into(),
                start_index: 0,
                shuffle: true
            }]
        );
        st_a.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st_a.focus, FocusZone::ArtistAction(2));
        assert_eq!(
            st_a.handle_event(PlatformEvent::Key(RemoteKey::Enter)),
            vec![UiAction::ToggleFollowArtist {
                artist_id: "ar1".into(),
                currently_following: false
            }]
        );
        assert!(st_a.artist_detail.page.is_following);

        // Discography filter switching
        st_a.focus = FocusZone::ArtistFilter(0);
        assert_eq!(st_a.artist_filtered_release_count(), 6); // 4 albums + 1 single + 1 appears_on
        st_a.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st_a.artist_detail.discography_filter, ArtistDiscographyFilter::Albums);
        assert_eq!(st_a.artist_filtered_release_count(), 4);
        st_a.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st_a.artist_detail.discography_filter, ArtistDiscographyFilter::Singles);
        assert_eq!(st_a.artist_filtered_release_count(), 1);

        // Related artist opens new ArtistDetail
        st_a.focus = FocusZone::ArtistRelated(0);
        let rel_acts = st_a.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st_a.screen, ScreenId::ArtistDetail);
        assert_eq!(st_a.artist_detail.artist_id, "ar2");
        assert!(matches!(
            rel_acts.first(),
            Some(UiAction::OpenArtist { artist_id, .. }) if artist_id == "ar2"
        ));
    }

    #[test]
    fn test_long_press_ok_track_context_menu_and_playlist_picker() {
        let mut st = UiState::demo_for_screen(ScreenId::CollectionDetail);
        let _ = st.tick_changed(0.01); // settle initial lyric sync
        st.focus = FocusZone::CollectionTrack(0);

        // Short press (<450ms) plays track on KeyUp without opening menu
        assert!(st.handle_event(PlatformEvent::Key(RemoteKey::Enter)).is_empty());
        assert!(st.is_animating());
        assert!(!st.tick_changed(0.10));
        assert!(st.track_menu.is_none());
        let play = st.handle_event(PlatformEvent::KeyUp(RemoteKey::Enter));
        assert_eq!(play, vec![UiAction::PlayUri("spotify:track:t1".into())]);
        assert!(st.track_menu.is_none());

        // Long press (>= 450 ms) opens TrackContextMenu, and subsequent KeyUp does NOT play
        assert!(st.handle_event(PlatformEvent::Key(RemoteKey::Enter)).is_empty());
        assert!(st.handle_event(PlatformEvent::KeyRepeat(RemoteKey::Enter)).is_empty());
        let mut opened = false;
        for _ in 0..6 {
            if st.tick_changed(0.10) && st.track_menu.is_some() {
                opened = true;
                break;
            }
        }
        assert!(opened, "Long-press OK >= 450ms must open TrackContextMenu");
        assert!(st.handle_event(PlatformEvent::KeyUp(RemoteKey::Enter)).is_empty());

        // Item 0: Play Next
        let a_next = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(matches!(a_next.first(), Some(UiAction::PlayTrackNext(t)) if t.id == "t1"));
        assert!(st.track_menu.is_none());
        assert_eq!(st.focus, FocusZone::CollectionTrack(0));

        // Re-open menu -> select Add to Playlist (index 3) -> pick playlist 1
        assert!(st.open_track_menu());
        assert!(st.track_menu.is_some());
        for _ in 0..3 {
            st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        }
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(st.track_menu.as_ref().unwrap().picking_playlist);
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        let a_add = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(matches!(
            a_add.first(),
            Some(UiAction::AddTrackToPlaylist { playlist_id, track_uri, .. })
                if playlist_id == "pl2" && track_uri == "spotify:track:t1"
        ));
        assert!(st.track_menu.is_none());
    }

    #[test]
    fn test_idempotent_media_keys_and_localized_liked_songs() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        st.playback.is_playing = true;
        // Play is idempotent: always emits UiAction::Play even when already playing
        assert_eq!(st.handle_event(PlatformEvent::Key(RemoteKey::Play)), vec![UiAction::Play]);
        assert!(st.playback.is_playing);
        // Pause & Stop always emit UiAction::Pause even when already paused
        assert_eq!(st.handle_event(PlatformEvent::Key(RemoteKey::Pause)), vec![UiAction::Pause]);
        assert!(!st.playback.is_playing);
        assert_eq!(st.handle_event(PlatformEvent::Key(RemoteKey::Stop)), vec![UiAction::Pause]);
        // FastForward / Rewind emit NextTrack / PrevTrack
        assert_eq!(st.handle_event(PlatformEvent::Key(RemoteKey::FastForward)), vec![UiAction::NextTrack]);
        assert_eq!(st.handle_event(PlatformEvent::Key(RemoteKey::Rewind)), vec![UiAction::PrevTrack]);

        // Russian localization for Liked Songs in Home shortcuts & Library
        st.ui_lang = Lang::Ru;
        let shortcuts = st.resolved_home_shortcuts();
        assert_eq!(shortcuts[0].title, "Любимые треки");
        assert_eq!(st.home_shortcut_at(0).unwrap().title, "Любимые треки");

        let mut st_lib = UiState::demo_for_screen(ScreenId::Library);
        st_lib.ui_lang = Lang::Ru;
        st_lib.focus = FocusZone::LibraryItem(0);
        let acts = st_lib.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st_lib.collection_detail.title, "Любимые треки");
        assert!(matches!(
            acts.first(),
            Some(UiAction::OpenCollection { title, .. }) if title == "Любимые треки"
        ));
    }
}
