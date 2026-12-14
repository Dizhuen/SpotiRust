//! Spotify TV 10-screen UI state machine, LG Magic Remote D-pad & Air-Mouse
//! navigation, smooth scroll interpolation, and rich demo state factory.

use spotirust_api::SearchGeneration;
use spotirust_core::models::{
    AlbumSummary, ArtistSummary, ConnectDevice, ContentKind, HomeFeed, HomeShelf, JamGuest,
    JamSession, LyricLine, Lyrics, PlaybackContext, PlaybackState, PlaylistSummary, RadioStation,
    RepeatMode, SearchResults, ShortcutCard, ShowSummary, Track, UserProfile,
};
use spotirust_webos::{PlatformEvent, RemoteKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenId {
    Home,
    NowPlaying,
    Lyrics,
    Queue,
    Library,
    Search,
    Radio,
    Jam,
    Devices,
    Login,
}

impl ScreenId {
    pub const ALL: [ScreenId; 10] = [
        ScreenId::Home,
        ScreenId::NowPlaying,
        ScreenId::Lyrics,
        ScreenId::Queue,
        ScreenId::Library,
        ScreenId::Search,
        ScreenId::Radio,
        ScreenId::Jam,
        ScreenId::Devices,
        ScreenId::Login,
    ];

    pub fn filename(self) -> &'static str {
        match self {
            ScreenId::Home => "01_home.png",
            ScreenId::NowPlaying => "02_now_playing.png",
            ScreenId::Lyrics => "03_lyrics.png",
            ScreenId::Queue => "04_queue.png",
            ScreenId::Library => "05_library.png",
            ScreenId::Search => "06_search.png",
            ScreenId::Radio => "07_radio.png",
            ScreenId::Jam => "08_jam.png",
            ScreenId::Devices => "09_devices.png",
            ScreenId::Login => "10_login.png",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryTab {
    LikedSongs,
    Playlists,
    Albums,
    Artists,
    Shows,
}

impl LibraryTab {
    pub const ALL: [LibraryTab; 5] = [
        LibraryTab::LikedSongs,
        LibraryTab::Playlists,
        LibraryTab::Albums,
        LibraryTab::Artists,
        LibraryTab::Shows,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LibraryTab::LikedSongs => "Liked Songs",
            LibraryTab::Playlists => "Playlists",
            LibraryTab::Albums => "Albums",
            LibraryTab::Artists => "Artists",
            LibraryTab::Shows => "Shows",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Tracks,
    Artists,
    Albums,
    Playlists,
}

impl SearchFilter {
    pub const ALL: [SearchFilter; 5] = [
        SearchFilter::All,
        SearchFilter::Tracks,
        SearchFilter::Artists,
        SearchFilter::Albums,
        SearchFilter::Playlists,
    ];

    pub fn index(self) -> usize {
        match self {
            SearchFilter::All => 0,
            SearchFilter::Tracks => 1,
            SearchFilter::Artists => 2,
            SearchFilter::Albums => 3,
            SearchFilter::Playlists => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SearchFilter::All => "All",
            SearchFilter::Tracks => "Tracks",
            SearchFilter::Artists => "Artists",
            SearchFilter::Albums => "Albums",
            SearchFilter::Playlists => "Playlists",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusZone {
    MiniPlayer,
    TopNav(usize),
    Shortcuts(usize),
    Shelf(usize),
    NowPlayingControls(usize),
    LyricsLine(usize),
    QueueList(usize),
    LibraryTabs(usize),
    LibraryGrid(usize),
    SearchKeyboard(usize, usize),
    SearchLangToggle,
    SearchDigits(usize),
    SearchFilter(usize),
    SearchResults(usize),
    RadioActions(usize),
    RadioTracks(usize),
    JamControls(usize),
    DevicesList(usize),
    LoginActions(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    Navigate(ScreenId),
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    SeekRelativeMs(i32),
    ToggleShuffle,
    CycleRepeat,
    ToggleLike,
    PlayUri(String),
    QueueUri(String),
    StartRadio(String),
    TransferDevice(String),
    VolumeDelta(i8),
    ToggleMute,
    EndJam,
    ToggleJamGuests,
    SearchQueryChanged { query: String, generation: u64 },
    RefreshPairing,
    ToggleLanguage,
    Quit,
}

pub const SEARCH_KB_ROWS: [&[&str]; 5] = [
    &["A", "B", "C", "D", "E", "F", "G"],
    &["H", "I", "J", "K", "L", "M", "N"],
    &["O", "P", "Q", "R", "S", "T", "U"],
    &["V", "W", "X", "Y", "Z", "0", "1"],
    &["SPACE", "DEL", "CLR", "GO", "2", "3", "4"],
];

pub const SEARCH_KB_ROWS_RU: [&[&str]; 4] = [
    &["А", "Б", "В", "Г", "Д", "Е", "Ж"],
    &["З", "И", "Й", "К", "Л", "М", "Н"],
    &["О", "П", "Р", "С", "Т", "У", "Ф"],
    &["Х", "Ц", "Ч", "Ш", "Щ", "Ы", "Я"],
];

pub const SEARCH_KB_DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// Left-to-right visual order of Now Playing transport controls matching `render.rs`.
pub const NOW_PLAYING_VISUAL_ORDER: [usize; 10] = [5, 3, 0, 1, 2, 4, 6, 7, 8, 9];

/// Spotifast-style 6-item left sidebar screens mapped to `FocusZone::TopNav(0..=5)`.
pub const SIDEBAR_SCREENS: [ScreenId; 6] = [
    ScreenId::Home,
    ScreenId::Search,
    ScreenId::Library,
    ScreenId::Radio,
    ScreenId::Jam,
    ScreenId::Devices,
];

pub struct UiState {
    pub screen: ScreenId,
    pub history: Vec<ScreenId>,
    pub focus: FocusZone,
    pub user: UserProfile,
    pub home: HomeFeed,
    pub playback: PlaybackState,
    pub lyrics: Lyrics,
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
    pub status_message: Option<String>,
    pub status_expires_ms: u64,
    pub offline: bool,
    pub rate_limit_until_ms: u64,
    pub scroll_y: f32,
    pub target_scroll_y: f32,
}

impl UiState {
    /// Clean production state starting on `ScreenId::Login` with zero demo/hardcoded data.
    pub fn new() -> Self {
        Self {
            screen: ScreenId::Login,
            history: Vec::new(),
            focus: Self::default_focus_for(ScreenId::Login),
            user: UserProfile::default(),
            home: HomeFeed::default(),
            playback: PlaybackState::default(),
            lyrics: Lyrics::default(),
            queue_up_next: Vec::new(),
            library_tab: LibraryTab::LikedSongs,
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
            status_message: None,
            status_expires_ms: 0,
            offline: false,
            rate_limit_until_ms: 0,
            scroll_y: 0.0,
            target_scroll_y: 0.0,
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>, now_ms: u64, duration_ms: u64) {
        self.status_message = Some(msg.into());
        self.status_expires_ms = now_ms.saturating_add(duration_ms);
    }

    pub fn clear_expired_status(&mut self, now_ms: u64) {
        if self.status_expires_ms > 0 && now_ms >= self.status_expires_ms && !self.offline {
            self.status_message = None;
            self.status_expires_ms = 0;
        }
        if self.rate_limit_until_ms > 0 && now_ms >= self.rate_limit_until_ms {
            self.rate_limit_until_ms = 0;
        }
    }

    pub fn set_rate_limited(&mut self, retry_after_secs: u64, now_ms: u64) {
        let secs = retry_after_secs.max(1);
        let dur_ms = secs.saturating_mul(1000);
        self.rate_limit_until_ms = now_ms.saturating_add(dur_ms);
        self.set_status(
            format!("Spotify API rate limit: retry in {}s", secs),
            now_ms,
            dur_ms.max(4000),
        );
    }

    pub fn is_rate_limited(&self, now_ms: u64) -> bool {
        self.rate_limit_until_ms > now_ms
    }

    pub fn set_offline(&mut self, offline: bool, now_ms: u64) {
        if offline {
            self.offline = true;
            self.status_message = Some("Offline: reconnecting to Spotify...".into());
            self.status_expires_ms = 0;
        } else if self.offline {
            self.offline = false;
            self.set_status("Connection restored", now_ms, 3000);
        }
    }

    pub fn navigate(&mut self, next: ScreenId) {
        if self.screen != next {
            self.history.push(self.screen);
            self.screen = next;
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
            self.focus = Self::default_focus_for(next);
        }
    }

    pub fn go_back(&mut self) -> Option<UiAction> {
        if let Some(prev) = self.history.pop() {
            self.screen = prev;
            self.scroll_y = 0.0;
            self.target_scroll_y = 0.0;
            self.focus = Self::default_focus_for(prev);
            Some(UiAction::Navigate(prev))
        } else if self.screen != ScreenId::Home && self.screen != ScreenId::Login {
            self.screen = ScreenId::Home;
            self.focus = Self::default_focus_for(ScreenId::Home);
            Some(UiAction::Navigate(ScreenId::Home))
        } else {
            None
        }
    }

    pub fn sidebar_index_for(screen: ScreenId) -> usize {
        SIDEBAR_SCREENS
            .iter()
            .position(|&s| s == screen)
            .unwrap_or(0)
    }

    pub fn default_focus_for(screen: ScreenId) -> FocusZone {
        match screen {
            ScreenId::Home => FocusZone::Shortcuts(0),
            ScreenId::NowPlaying => FocusZone::NowPlayingControls(1),
            ScreenId::Lyrics => FocusZone::LyricsLine(0),
            ScreenId::Queue => FocusZone::QueueList(0),
            ScreenId::Library => FocusZone::LibraryTabs(0),
            ScreenId::Search => FocusZone::SearchKeyboard(0, 0),
            ScreenId::Radio => FocusZone::RadioActions(0),
            ScreenId::Jam => FocusZone::JamControls(0),
            ScreenId::Devices => FocusZone::DevicesList(0),
            ScreenId::Login => FocusZone::LoginActions(0),
        }
    }

    pub fn tick(&mut self, dt_secs: f32) {
        let alpha = (dt_secs * 12.0).clamp(0.05, 1.0);
        self.scroll_y += (self.target_scroll_y - self.scroll_y) * alpha;
    }

    pub fn handle_event(&mut self, event: PlatformEvent) -> Vec<UiAction> {
        let mut actions = Vec::new();
        match event {
            PlatformEvent::Quit => {
                actions.push(UiAction::Quit);
            }
            PlatformEvent::Wheel(dy) => {
                self.target_scroll_y = (self.target_scroll_y - dy as f32 * 40.0).clamp(0.0, 900.0);
                let key = if dy > 0 { RemoteKey::Up } else { RemoteKey::Down };
                self.handle_key(key, &mut actions);
            }
            PlatformEvent::PointerClick { x, y } => {
                self.handle_pointer_click(x, y, &mut actions);
            }
            PlatformEvent::Key(key) => {
                self.handle_key(key, &mut actions);
            }
            PlatformEvent::Background
            | PlatformEvent::Foreground
            | PlatformEvent::Resize(_, _)
            | PlatformEvent::Tick => {}
        }
        actions
    }

    fn handle_pointer_click(&mut self, x: i32, y: i32, actions: &mut Vec<UiAction>) {
        let fx = x as f32;
        let fy = y as f32;
        // Top navigation bar hit targets (1280x720 logical coordinates)
        if fy >= 14.0 && fy <= 62.0 {
            if fx >= 32.0 && fx <= 255.0 {
                self.navigate(ScreenId::NowPlaying);
                actions.push(UiAction::Navigate(ScreenId::NowPlaying));
                return;
            }
            if fx >= 370.0 && fx <= 475.0 {
                self.navigate(ScreenId::Home);
                actions.push(UiAction::Navigate(ScreenId::Home));
                return;
            }
            if fx >= 490.0 && fx <= 600.0 {
                self.navigate(ScreenId::Search);
                actions.push(UiAction::Navigate(ScreenId::Search));
                return;
            }
            if fx >= 615.0 && fx <= 775.0 {
                self.navigate(ScreenId::Library);
                actions.push(UiAction::Navigate(ScreenId::Library));
                return;
            }
            if fx >= 1020.0 && fx <= 1248.0 {
                self.navigate(ScreenId::Devices);
                actions.push(UiAction::Navigate(ScreenId::Devices));
                return;
            }
        }
        // Fallback: activate currently focused item when clicking in body
        self.activate_focused(actions);
    }

    fn handle_key(&mut self, key: RemoteKey, actions: &mut Vec<UiAction>) {
        match key {
            RemoteKey::Back => {
                if let Some(act) = self.go_back() {
                    actions.push(act);
                }
            }
            RemoteKey::Play => {
                self.playback.is_playing = true;
                actions.push(UiAction::TogglePlayPause);
            }
            RemoteKey::Pause => {
                self.playback.is_playing = false;
                actions.push(UiAction::TogglePlayPause);
            }
            RemoteKey::PlayPause => {
                self.playback.is_playing = !self.playback.is_playing;
                actions.push(UiAction::TogglePlayPause);
            }
            RemoteKey::NextTrack => actions.push(UiAction::NextTrack),
            RemoteKey::PrevTrack => actions.push(UiAction::PrevTrack),
            RemoteKey::Rewind => actions.push(UiAction::SeekRelativeMs(-10_000)),
            RemoteKey::FastForward => actions.push(UiAction::SeekRelativeMs(10_000)),
            RemoteKey::VolumeUp => actions.push(UiAction::VolumeDelta(5)),
            RemoteKey::VolumeDown => actions.push(UiAction::VolumeDelta(-5)),
            RemoteKey::Mute => actions.push(UiAction::ToggleMute),
            RemoteKey::ChannelUp => {
                self.target_scroll_y = (self.target_scroll_y - 120.0).max(0.0);
            }
            RemoteKey::ChannelDown => {
                self.target_scroll_y = (self.target_scroll_y + 120.0).min(900.0);
            }
            // Color key shortcuts (Spotify TV quick shortcuts)
            RemoteKey::Red => {
                if let Some(ref mut tr) = self.playback.track {
                    tr.liked = !tr.liked;
                }
                actions.push(UiAction::ToggleLike);
            }
            RemoteKey::Green => {
                self.navigate(ScreenId::Queue);
                actions.push(UiAction::Navigate(ScreenId::Queue));
            }
            RemoteKey::Yellow => {
                self.navigate(ScreenId::Lyrics);
                actions.push(UiAction::Navigate(ScreenId::Lyrics));
            }
            RemoteKey::Blue => {
                let target = if self.screen == ScreenId::Jam {
                    ScreenId::Devices
                } else {
                    ScreenId::Jam
                };
                self.navigate(target);
                actions.push(UiAction::Navigate(target));
            }
            RemoteKey::Digit(d) => {
                if self.screen == ScreenId::Search {
                    let ch = char::from(b'0' + (d % 10));
                    self.push_search_char(ch, actions);
                }
            }
            RemoteKey::Up | RemoteKey::Down | RemoteKey::Left | RemoteKey::Right => {
                self.move_focus(key);
            }
            RemoteKey::Enter => {
                self.activate_focused(actions);
            }
            RemoteKey::Stop => {
                self.playback.is_playing = false;
                actions.push(UiAction::TogglePlayPause);
            }
        }
    }

    fn move_focus(&mut self, dir: RemoteKey) {
        match (self.screen, self.focus, dir) {
            // Spotifast-style left sidebar navigation (`TopNav(0..=5)`) + MiniPlayer
            (_, FocusZone::MiniPlayer, RemoteKey::Down) => {
                self.focus = FocusZone::TopNav(0);
            }
            (_, FocusZone::MiniPlayer, RemoteKey::Right) => {
                self.focus = self.body_focus_for_current_screen();
            }
            (_, FocusZone::TopNav(i), RemoteKey::Up) => {
                self.focus = if i > 0 {
                    FocusZone::TopNav(i - 1)
                } else {
                    FocusZone::MiniPlayer
                };
            }
            (_, FocusZone::TopNav(i), RemoteKey::Down) => {
                if i + 1 < SIDEBAR_SCREENS.len() {
                    self.focus = FocusZone::TopNav(i + 1);
                }
            }
            (_, FocusZone::TopNav(_), RemoteKey::Right) => {
                self.focus = self.body_focus_for_current_screen();
            }

            // Home: 2x4 Shortcuts grid + horizontal Shelf
            (ScreenId::Home, FocusZone::Shortcuts(idx), RemoteKey::Left) => {
                if idx % 4 > 0 {
                    self.focus = FocusZone::Shortcuts(idx - 1);
                } else {
                    self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Home));
                }
            }
            (ScreenId::Home, FocusZone::Shortcuts(idx), RemoteKey::Right) => {
                let max = self.home.shortcuts.len().min(8);
                if idx % 4 < 3 && idx + 1 < max {
                    self.focus = FocusZone::Shortcuts(idx + 1);
                }
            }
            (ScreenId::Home, FocusZone::Shortcuts(idx), RemoteKey::Up) => {
                if idx >= 4 {
                    self.focus = FocusZone::Shortcuts(idx - 4);
                } else {
                    self.focus = FocusZone::TopNav(0);
                }
            }
            (ScreenId::Home, FocusZone::Shortcuts(idx), RemoteKey::Down) => {
                let max = self.home.shortcuts.len().min(8);
                let shelf_len = self
                    .home
                    .shelves
                    .first()
                    .map(|s| s.items.len().min(6))
                    .unwrap_or(0);
                if idx + 4 < max {
                    self.focus = FocusZone::Shortcuts(idx + 4);
                } else if shelf_len > 0 {
                    self.focus = FocusZone::Shelf((idx % 4).min(shelf_len - 1));
                }
            }
            (ScreenId::Home, FocusZone::Shelf(idx), RemoteKey::Left) => {
                if idx > 0 {
                    self.focus = FocusZone::Shelf(idx - 1);
                } else {
                    self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Home));
                }
            }
            (ScreenId::Home, FocusZone::Shelf(idx), RemoteKey::Right) => {
                let shelf_len = self
                    .home
                    .shelves
                    .first()
                    .map(|s| s.items.len().min(6))
                    .unwrap_or(0);
                if idx + 1 < shelf_len {
                    self.focus = FocusZone::Shelf(idx + 1);
                }
            }
            (ScreenId::Home, FocusZone::Shelf(idx), RemoteKey::Up) => {
                let row2 = 4 + idx.min(3);
                let max = self.home.shortcuts.len().min(8);
                if row2 < max {
                    self.focus = FocusZone::Shortcuts(row2);
                } else if max > 0 {
                    self.focus = FocusZone::Shortcuts(max - 1);
                } else {
                    self.focus = FocusZone::TopNav(0);
                }
            }

            // Now Playing: visual left-to-right order [5, 3, 0, 1, 2, 4, 6, 7, 8, 9]
            (ScreenId::NowPlaying, FocusZone::NowPlayingControls(i), RemoteKey::Left) => {
                if let Some(pos) = NOW_PLAYING_VISUAL_ORDER.iter().position(|&x| x == i) {
                    if pos > 0 {
                        self.focus = FocusZone::NowPlayingControls(NOW_PLAYING_VISUAL_ORDER[pos - 1]);
                    }
                }
            }
            (ScreenId::NowPlaying, FocusZone::NowPlayingControls(i), RemoteKey::Right) => {
                if let Some(pos) = NOW_PLAYING_VISUAL_ORDER.iter().position(|&x| x == i) {
                    if pos + 1 < NOW_PLAYING_VISUAL_ORDER.len() {
                        self.focus = FocusZone::NowPlayingControls(NOW_PLAYING_VISUAL_ORDER[pos + 1]);
                    }
                }
            }

            // Lyrics (fullscreen without top bar)
            (ScreenId::Lyrics, FocusZone::LyricsLine(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::LyricsLine(i - 1);
                    self.target_scroll_y = ((i - 1).saturating_sub(2) as f32 * 78.0).max(0.0);
                }
            }
            (ScreenId::Lyrics, FocusZone::LyricsLine(i), RemoteKey::Down) => {
                if i + 1 < self.lyrics.lines.len() {
                    self.focus = FocusZone::LyricsLine(i + 1);
                    self.target_scroll_y = ((i + 1).saturating_sub(2) as f32 * 78.0).min(900.0);
                }
            }

            // Queue
            (ScreenId::Queue, FocusZone::QueueList(_), RemoteKey::Left) => {
                self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Queue));
            }
            (ScreenId::Queue, FocusZone::QueueList(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::QueueList(i - 1);
                }
            }
            (ScreenId::Queue, FocusZone::QueueList(i), RemoteKey::Down) => {
                if i + 1 < self.queue_up_next.len() {
                    self.focus = FocusZone::QueueList(i + 1);
                }
            }

            // Library (4-column grid matching render.rs)
            (ScreenId::Library, FocusZone::LibraryTabs(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::LibraryTabs(i - 1);
                    self.library_tab = LibraryTab::ALL[i - 1];
                } else {
                    self.focus = FocusZone::TopNav(2);
                }
            }
            (ScreenId::Library, FocusZone::LibraryTabs(i), RemoteKey::Down) => {
                if i + 1 < LibraryTab::ALL.len() {
                    self.focus = FocusZone::LibraryTabs(i + 1);
                    self.library_tab = LibraryTab::ALL[i + 1];
                }
            }
            (ScreenId::Library, FocusZone::LibraryTabs(_), RemoteKey::Left) => {
                self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Library));
            }
            (ScreenId::Library, FocusZone::LibraryTabs(_), RemoteKey::Right) => {
                if self.library_item_count() > 0 {
                    self.focus = FocusZone::LibraryGrid(0);
                }
            }
            (ScreenId::Library, FocusZone::LibraryGrid(i), RemoteKey::Left) => {
                if i % 4 == 0 {
                    let tab_idx = LibraryTab::ALL
                        .iter()
                        .position(|t| *t == self.library_tab)
                        .unwrap_or(0);
                    self.focus = FocusZone::LibraryTabs(tab_idx);
                } else {
                    self.focus = FocusZone::LibraryGrid(i - 1);
                }
            }
            (ScreenId::Library, FocusZone::LibraryGrid(i), RemoteKey::Right) => {
                let max = self.library_item_count().min(8);
                if i + 1 < max {
                    self.focus = FocusZone::LibraryGrid(i + 1);
                }
            }
            (ScreenId::Library, FocusZone::LibraryGrid(i), RemoteKey::Down) => {
                let max = self.library_item_count().min(8);
                if i + 4 < max {
                    self.focus = FocusZone::LibraryGrid(i + 4);
                }
            }
            (ScreenId::Library, FocusZone::LibraryGrid(i), RemoteKey::Up) => {
                if i >= 4 {
                    self.focus = FocusZone::LibraryGrid(i - 4);
                } else {
                    self.focus = FocusZone::TopNav(2);
                }
            }

            // Search OSK: rows 0..=2 (7 keys), row 3 (5 keys + EN/RU), digits 0..=9, actions (SPACE/DEL/CLR/GO), filter pills, results
            (ScreenId::Search, FocusZone::SearchKeyboard(r, c), RemoteKey::Left) => {
                if c > 0 {
                    self.focus = FocusZone::SearchKeyboard(r, c - 1);
                } else {
                    self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Search));
                }
            }
            (ScreenId::Search, FocusZone::SearchKeyboard(r, c), RemoteKey::Right) => {
                if r < 3 {
                    if c + 1 < 7 {
                        self.focus = FocusZone::SearchKeyboard(r, c + 1);
                    } else {
                        self.focus = self.search_right_pane_focus();
                    }
                } else if r == 3 {
                    if c + 1 < 5 {
                        self.focus = FocusZone::SearchKeyboard(3, c + 1);
                    } else {
                        self.focus = FocusZone::SearchLangToggle;
                    }
                } else {
                    // Row 4: SPACE(0), DEL(1), CLR(2), GO(3)
                    if c + 1 < 4 {
                        self.focus = FocusZone::SearchKeyboard(4, c + 1);
                    } else {
                        self.focus = self.search_right_pane_focus();
                    }
                }
            }
            (ScreenId::Search, FocusZone::SearchKeyboard(r, c), RemoteKey::Up) => {
                if r == 0 {
                    self.focus = FocusZone::TopNav(1);
                } else if r == 4 {
                    self.focus = FocusZone::SearchDigits((c * 2).min(9));
                } else {
                    self.focus = FocusZone::SearchKeyboard(r - 1, c.min(6));
                }
            }
            (ScreenId::Search, FocusZone::SearchKeyboard(r, c), RemoteKey::Down) => {
                if r < 2 {
                    self.focus = FocusZone::SearchKeyboard(r + 1, c);
                } else if r == 2 {
                    if c < 5 {
                        self.focus = FocusZone::SearchKeyboard(3, c);
                    } else {
                        self.focus = FocusZone::SearchLangToggle;
                    }
                } else if r == 3 {
                    self.focus = FocusZone::SearchDigits(c.min(9));
                }
            }
            (ScreenId::Search, FocusZone::SearchLangToggle, RemoteKey::Left) => {
                self.focus = FocusZone::SearchKeyboard(3, 4);
            }
            (ScreenId::Search, FocusZone::SearchLangToggle, RemoteKey::Right) => {
                self.focus = self.search_right_pane_focus();
            }
            (ScreenId::Search, FocusZone::SearchLangToggle, RemoteKey::Up) => {
                self.focus = FocusZone::SearchKeyboard(2, 5);
            }
            (ScreenId::Search, FocusZone::SearchLangToggle, RemoteKey::Down) => {
                self.focus = FocusZone::SearchDigits(7);
            }
            (ScreenId::Search, FocusZone::SearchDigits(d), RemoteKey::Left) => {
                if d > 0 {
                    self.focus = FocusZone::SearchDigits(d - 1);
                } else {
                    self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Search));
                }
            }
            (ScreenId::Search, FocusZone::SearchDigits(d), RemoteKey::Right) => {
                if d + 1 < SEARCH_KB_DIGITS.len() {
                    self.focus = FocusZone::SearchDigits(d + 1);
                } else {
                    self.focus = self.search_right_pane_focus();
                }
            }
            (ScreenId::Search, FocusZone::SearchDigits(d), RemoteKey::Up) => {
                if d < 5 {
                    self.focus = FocusZone::SearchKeyboard(3, d);
                } else {
                    self.focus = FocusZone::SearchLangToggle;
                }
            }
            (ScreenId::Search, FocusZone::SearchDigits(d), RemoteKey::Down) => {
                self.focus = FocusZone::SearchKeyboard(4, (d / 3).min(3));
            }
            (ScreenId::Search, FocusZone::SearchFilter(f), RemoteKey::Left) => {
                if f > 0 {
                    self.focus = FocusZone::SearchFilter(f - 1);
                } else {
                    self.focus = FocusZone::SearchKeyboard(0, 6);
                }
            }
            (ScreenId::Search, FocusZone::SearchFilter(f), RemoteKey::Right) => {
                if f + 1 < SearchFilter::ALL.len() {
                    self.focus = FocusZone::SearchFilter(f + 1);
                }
            }
            (ScreenId::Search, FocusZone::SearchFilter(_), RemoteKey::Up) => {
                self.focus = FocusZone::TopNav(1);
            }
            (ScreenId::Search, FocusZone::SearchFilter(_), RemoteKey::Down) => {
                if self.search_result_count() > 0 {
                    self.focus = FocusZone::SearchResults(0);
                }
            }
            (ScreenId::Search, FocusZone::SearchResults(_), RemoteKey::Left) => {
                self.focus = FocusZone::SearchKeyboard(0, 6);
            }
            (ScreenId::Search, FocusZone::SearchResults(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::SearchResults(i - 1);
                } else {
                    self.focus = FocusZone::SearchFilter(self.search_filter.index());
                }
            }
            (ScreenId::Search, FocusZone::SearchResults(i), RemoteKey::Down) => {
                if i + 1 < self.search_result_count() {
                    self.focus = FocusZone::SearchResults(i + 1);
                }
            }

            // Radio
            (ScreenId::Radio, FocusZone::RadioActions(i), RemoteKey::Right) => {
                if i == 0 {
                    self.focus = FocusZone::RadioActions(1);
                }
            }
            (ScreenId::Radio, FocusZone::RadioActions(i), RemoteKey::Left) => {
                if i > 0 {
                    self.focus = FocusZone::RadioActions(i - 1);
                } else {
                    self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Radio));
                }
            }
            (ScreenId::Radio, FocusZone::RadioTracks(_), RemoteKey::Left) => {
                self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Radio));
            }
            (ScreenId::Radio, FocusZone::RadioActions(_), RemoteKey::Up) => {
                self.focus = FocusZone::TopNav(0);
            }
            (ScreenId::Radio, FocusZone::RadioActions(_), RemoteKey::Down) => {
                if !self.radio.tracks.is_empty() {
                    self.focus = FocusZone::RadioTracks(0);
                }
            }
            (ScreenId::Radio, FocusZone::RadioTracks(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::RadioTracks(i - 1);
                } else {
                    self.focus = FocusZone::RadioActions(0);
                }
            }
            (ScreenId::Radio, FocusZone::RadioTracks(i), RemoteKey::Down) => {
                if i + 1 < self.radio.tracks.len() {
                    self.focus = FocusZone::RadioTracks(i + 1);
                }
            }

            // Jam
            (ScreenId::Jam, FocusZone::JamControls(i), RemoteKey::Right)
            | (ScreenId::Jam, FocusZone::JamControls(i), RemoteKey::Down) => {
                if i < 2 {
                    self.focus = FocusZone::JamControls(i + 1);
                }
            }
            (ScreenId::Jam, FocusZone::JamControls(i), RemoteKey::Left) => {
                if i > 0 {
                    self.focus = FocusZone::JamControls(i - 1);
                } else {
                    self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Jam));
                }
            }
            (ScreenId::Jam, FocusZone::JamControls(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::JamControls(i - 1);
                }
            }

            // Devices (left sidebar + list)
            (ScreenId::Devices, FocusZone::DevicesList(_), RemoteKey::Left) => {
                self.focus = FocusZone::TopNav(Self::sidebar_index_for(ScreenId::Devices));
            }
            (ScreenId::Devices, FocusZone::DevicesList(i), RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::DevicesList(i - 1);
                } else {
                    self.focus = FocusZone::TopNav(0);
                }
            }
            (ScreenId::Devices, FocusZone::DevicesList(i), RemoteKey::Down) => {
                if i + 1 < self.devices.len() {
                    self.focus = FocusZone::DevicesList(i + 1);
                }
            }

            // Login
            (ScreenId::Login, FocusZone::LoginActions(i), RemoteKey::Right | RemoteKey::Down) => {
                if i == 0 {
                    self.focus = FocusZone::LoginActions(1);
                }
            }
            (ScreenId::Login, FocusZone::LoginActions(i), RemoteKey::Left | RemoteKey::Up) => {
                if i > 0 {
                    self.focus = FocusZone::LoginActions(i - 1);
                }
            }
            (ScreenId::Login, _, RemoteKey::Left | RemoteKey::Right | RemoteKey::Up | RemoteKey::Down) => {
                self.focus = FocusZone::LoginActions(0);
            }
            _ => {}
        }
    }

    fn body_focus_for_current_screen(&self) -> FocusZone {
        match self.screen {
            ScreenId::Home => {
                if !self.home.shortcuts.is_empty() {
                    FocusZone::Shortcuts(0)
                } else if self.home.shelves.first().map(|s| !s.items.is_empty()).unwrap_or(false) {
                    FocusZone::Shelf(0)
                } else {
                    self.focus
                }
            }
            ScreenId::Devices => {
                if !self.devices.is_empty() {
                    FocusZone::DevicesList(0)
                } else {
                    self.focus
                }
            }
            other => Self::default_focus_for(other),
        }
    }

    fn search_right_pane_focus(&self) -> FocusZone {
        if self.search_result_count() > 0 {
            FocusZone::SearchResults(0)
        } else {
            FocusZone::SearchFilter(self.search_filter.index())
        }
    }

    pub fn search_result_count(&self) -> usize {
        match self.search_filter {
            SearchFilter::All => {
                self.search_results.tracks.len()
                    + self.search_results.artists.len()
                    + self.search_results.albums.len()
                    + self.search_results.playlists.len()
            }
            SearchFilter::Tracks => self.search_results.tracks.len(),
            SearchFilter::Artists => self.search_results.artists.len(),
            SearchFilter::Albums => self.search_results.albums.len(),
            SearchFilter::Playlists => self.search_results.playlists.len(),
        }
    }

    fn search_result_uri_at(&self, i: usize) -> Option<String> {
        match self.search_filter {
            SearchFilter::Tracks => self.search_results.tracks.get(i).map(|t| t.uri.clone()),
            SearchFilter::Artists => self.search_results.artists.get(i).map(|a| a.uri.clone()),
            SearchFilter::Albums => self.search_results.albums.get(i).map(|a| a.uri.clone()),
            SearchFilter::Playlists => self.search_results.playlists.get(i).map(|p| p.uri.clone()),
            SearchFilter::All => {
                let t_len = self.search_results.tracks.len();
                if i < t_len {
                    return Some(self.search_results.tracks[i].uri.clone());
                }
                let i = i - t_len;
                let a_len = self.search_results.artists.len();
                if i < a_len {
                    return Some(self.search_results.artists[i].uri.clone());
                }
                let i = i - a_len;
                let al_len = self.search_results.albums.len();
                if i < al_len {
                    return Some(self.search_results.albums[i].uri.clone());
                }
                let i = i - al_len;
                self.search_results.playlists.get(i).map(|p| p.uri.clone())
            }
        }
    }

    fn activate_focused(&mut self, actions: &mut Vec<UiAction>) {
        match self.focus {
            FocusZone::MiniPlayer => {
                self.navigate(ScreenId::NowPlaying);
                actions.push(UiAction::Navigate(ScreenId::NowPlaying));
            }
            FocusZone::TopNav(idx) => {
                if let Some(&target) = SIDEBAR_SCREENS.get(idx) {
                    self.navigate(target);
                    actions.push(UiAction::Navigate(target));
                }
            }
            FocusZone::Shortcuts(i) => {
                if let Some(card) = self.home.shortcuts.get(i) {
                    actions.push(UiAction::PlayUri(card.uri.clone()));
                }
            }
            FocusZone::Shelf(i) => {
                if let Some(shelf) = self.home.shelves.first() {
                    if let Some(card) = shelf.items.get(i) {
                        actions.push(UiAction::PlayUri(card.uri.clone()));
                    }
                }
            }
            FocusZone::NowPlayingControls(idx) => match idx {
                0 => actions.push(UiAction::PrevTrack),
                1 => {
                    self.playback.is_playing = !self.playback.is_playing;
                    actions.push(UiAction::TogglePlayPause);
                }
                2 => actions.push(UiAction::NextTrack),
                3 => {
                    self.playback.shuffle = !self.playback.shuffle;
                    actions.push(UiAction::ToggleShuffle);
                }
                4 => {
                    self.playback.repeat = self.playback.repeat.cycle();
                    actions.push(UiAction::CycleRepeat);
                }
                5 => {
                    if let Some(ref mut tr) = self.playback.track {
                        tr.liked = !tr.liked;
                    }
                    actions.push(UiAction::ToggleLike);
                }
                6 => {
                    self.navigate(ScreenId::Lyrics);
                    actions.push(UiAction::Navigate(ScreenId::Lyrics));
                }
                7 => {
                    self.navigate(ScreenId::Queue);
                    actions.push(UiAction::Navigate(ScreenId::Queue));
                }
                8 => {
                    self.navigate(ScreenId::Radio);
                    if let Some(ref tr) = self.playback.track {
                        actions.push(UiAction::StartRadio(tr.uri.clone()));
                    } else {
                        actions.push(UiAction::Navigate(ScreenId::Radio));
                    }
                }
                9 => {
                    self.navigate(ScreenId::Devices);
                    actions.push(UiAction::Navigate(ScreenId::Devices));
                }
                _ => {}
            },
            FocusZone::QueueList(i) => {
                if let Some(tr) = self.queue_up_next.get(i) {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            FocusZone::LibraryTabs(i) => {
                if let Some(tab) = LibraryTab::ALL.get(i) {
                    self.library_tab = *tab;
                }
            }
            FocusZone::LibraryGrid(i) => {
                if let Some(uri) = self.library_uri_at(i) {
                    actions.push(UiAction::PlayUri(uri));
                }
            }
            FocusZone::SearchKeyboard(r, c) => {
                let key_opt = if r < 4 && self.search_kb_ru {
                    SEARCH_KB_ROWS_RU.get(r).and_then(|row| row.get(c))
                } else {
                    SEARCH_KB_ROWS.get(r).and_then(|row| row.get(c))
                };
                if let Some(key) = key_opt {
                    match *key {
                        "SPACE" => self.push_search_char(' ', actions),
                        "DEL" => {
                            if self.search_query.pop().is_some() {
                                let g = self.search_gen.next();
                                self.search_pending = true;
                                actions.push(UiAction::SearchQueryChanged {
                                    query: self.search_query.clone(),
                                    generation: g,
                                });
                            }
                        }
                        "CLR" => {
                            if !self.search_query.is_empty() {
                                self.search_query.clear();
                                let g = self.search_gen.next();
                                self.search_pending = false;
                                actions.push(UiAction::SearchQueryChanged {
                                    query: String::new(),
                                    generation: g,
                                });
                            }
                        }
                        "GO" => {
                            let g = self.search_gen.next();
                            self.search_pending = true;
                            actions.push(UiAction::SearchQueryChanged {
                                query: self.search_query.clone(),
                                generation: g,
                            });
                        }
                        ch => {
                            if let Some(c0) = ch.chars().next() {
                                self.push_search_char(c0, actions);
                            }
                        }
                    }
                }
            }
            FocusZone::SearchLangToggle => {
                self.search_kb_ru = !self.search_kb_ru;
            }
            FocusZone::SearchDigits(d) => {
                if let Some(s) = SEARCH_KB_DIGITS.get(d) {
                    if let Some(c0) = s.chars().next() {
                        self.push_search_char(c0, actions);
                    }
                }
            }
            FocusZone::SearchFilter(f) => {
                if let Some(filter) = SearchFilter::ALL.get(f) {
                    self.search_filter = *filter;
                }
            }
            FocusZone::SearchResults(i) => {
                if let Some(uri) = self.search_result_uri_at(i) {
                    actions.push(UiAction::PlayUri(uri));
                }
            }
            FocusZone::RadioActions(0) => {
                if let Some(tr) = self.radio.tracks.first() {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            FocusZone::RadioActions(1) => {
                for tr in &self.radio.tracks {
                    actions.push(UiAction::QueueUri(tr.uri.clone()));
                }
            }
            FocusZone::RadioTracks(i) => {
                if let Some(tr) = self.radio.tracks.get(i) {
                    actions.push(UiAction::PlayUri(tr.uri.clone()));
                }
            }
            FocusZone::JamControls(0) => {
                if let Some(act) = self.go_back() {
                    actions.push(act);
                }
            }
            FocusZone::JamControls(1) => {
                self.jam.active = false;
                actions.push(UiAction::EndJam);
            }
            FocusZone::JamControls(2) => {
                self.show_jam_guests = !self.show_jam_guests;
                actions.push(UiAction::ToggleJamGuests);
            }
            FocusZone::DevicesList(i) => {
                if let Some(dev) = self.devices.get(i) {
                    let id = dev.id.clone();
                    for d in &mut self.devices {
                        d.is_active = d.id == id;
                    }
                    actions.push(UiAction::TransferDevice(id));
                }
            }
            FocusZone::LoginActions(0) => {
                actions.push(UiAction::RefreshPairing);
            }
            FocusZone::LoginActions(1) => {
                actions.push(UiAction::ToggleLanguage);
            }
            _ => {}
        }
    }

    fn push_search_char(&mut self, ch: char, actions: &mut Vec<UiAction>) {
        if self.search_query.chars().count() < 48 {
            self.search_query.push(ch);
            let g = self.search_gen.next();
            self.search_pending = true;
            actions.push(UiAction::SearchQueryChanged {
                query: self.search_query.clone(),
                generation: g,
            });
        }
    }

    pub fn library_item_count(&self) -> usize {
        match self.library_tab {
            LibraryTab::LikedSongs => self.liked_tracks.len(),
            LibraryTab::Playlists => self.playlists.len(),
            LibraryTab::Albums => self.albums.len(),
            LibraryTab::Artists => self.artists.len(),
            LibraryTab::Shows => self.shows.len(),
        }
    }

    fn library_uri_at(&self, i: usize) -> Option<String> {
        match self.library_tab {
            LibraryTab::LikedSongs => self.liked_tracks.get(i).map(|t| t.uri.clone()),
            LibraryTab::Playlists => self.playlists.get(i).map(|p| p.uri.clone()),
            LibraryTab::Albums => self.albums.get(i).map(|a| a.uri.clone()),
            LibraryTab::Artists => self.artists.get(i).map(|a| a.uri.clone()),
            LibraryTab::Shows => self.shows.get(i).map(|s| s.uri.clone()),
        }
    }

    /// Populates a complete, realistic Spotify TV state for any of the 10 screens.
    pub fn demo_for_screen(screen: ScreenId) -> Self {
        let track1 = sample_track("t1", "Duality", "Luna Li", "Duality", 218_000, true);
        let track2 = sample_track("t2", "Afterglow", "Luna Li", "Duality", 194_000, false);
        let track3 = sample_track(
            "t3",
            "American Teenager",
            "Ethel Cain",
            "Preacher's Daughter",
            258_000,
            true,
        );
        let track4 = sample_track(
            "t4",
            "grapejuice",
            "Oscar Anton",
            "Home of Sanity",
            175_000,
            false,
        );
        let track5 = sample_track("t5", "Too Young", "Alive City", "Too Young", 182_000, false);
        let track6 = sample_track(
            "t6",
            "Going Nowhere",
            "The Altons",
            "Heartache in Room 14",
            205_000,
            true,
        );

        let shortcuts = vec![
            ShortcutCard {
                id: "s1".into(),
                uri: "spotify:album:duality".into(),
                title: "Duality".into(),
                subtitle: "Album".into(),
                kind: ContentKind::Album,
                image_url: String::new(),
                accent_rgb: [214, 120, 72],
            },
            ShortcutCard {
                id: "s2".into(),
                uri: "spotify:playlist:goodvibes".into(),
                title: "Good Vibes".into(),
                subtitle: "Playlist".into(),
                kind: ContentKind::Playlist,
                image_url: String::new(),
                accent_rgb: [88, 164, 176],
            },
            ShortcutCard {
                id: "s3".into(),
                uri: "spotify:collection:tracks".into(),
                title: "Liked Songs".into(),
                subtitle: "328 songs".into(),
                kind: ContentKind::LikedSongs,
                image_url: String::new(),
                accent_rgb: [95, 75, 220],
            },
            ShortcutCard {
                id: "s4".into(),
                uri: "spotify:playlist:deepfocus".into(),
                title: "Deep Focus".into(),
                subtitle: "Playlist".into(),
                kind: ContentKind::Playlist,
                image_url: String::new(),
                accent_rgb: [72, 92, 118],
            },
            ShortcutCard {
                id: "s5".into(),
                uri: "spotify:show:todayexplained".into(),
                title: "Today, Explained".into(),
                subtitle: "Podcast".into(),
                kind: ContentKind::Show,
                image_url: String::new(),
                accent_rgb: [228, 198, 42],
            },
            ShortcutCard {
                id: "s6".into(),
                uri: "spotify:playlist:biginternet".into(),
                title: "Big on the internet".into(),
                subtitle: "Playlist".into(),
                kind: ContentKind::Playlist,
                image_url: String::new(),
                accent_rgb: [96, 152, 210],
            },
            ShortcutCard {
                id: "s7".into(),
                uri: "spotify:episode:ep17".into(),
                title: "Ep. 17 | RapCaviar".into(),
                subtitle: "Podcast".into(),
                kind: ContentKind::Episode,
                image_url: String::new(),
                accent_rgb: [204, 52, 68],
            },
            ShortcutCard {
                id: "s8".into(),
                uri: "spotify:playlist:throwback".into(),
                title: "Throwback Mix".into(),
                subtitle: "Mix".into(),
                kind: ContentKind::Playlist,
                image_url: String::new(),
                accent_rgb: [190, 48, 148],
            },
        ];

        let made_for_you = HomeShelf {
            id: "made_for_you".into(),
            title: "Made for you".into(),
            items: vec![
                ShortcutCard {
                    id: "m1".into(),
                    uri: "spotify:playlist:daylist".into(),
                    title: "daylist".into(),
                    subtitle: "dreamy indie afternoon".into(),
                    kind: ContentKind::Playlist,
                    image_url: String::new(),
                    accent_rgb: [240, 146, 108],
                },
                ShortcutCard {
                    id: "m2".into(),
                    uri: "spotify:playlist:releaseradar".into(),
                    title: "Release Radar".into(),
                    subtitle: "Catch all the latest music".into(),
                    kind: ContentKind::Playlist,
                    image_url: String::new(),
                    accent_rgb: [212, 168, 134],
                },
                ShortcutCard {
                    id: "m3".into(),
                    uri: "spotify:playlist:indiemix".into(),
                    title: "Indie Mix".into(),
                    subtitle: "Luna Li, Alvvays and more".into(),
                    kind: ContentKind::Playlist,
                    image_url: String::new(),
                    accent_rgb: [84, 154, 198],
                },
                ShortcutCard {
                    id: "m4".into(),
                    uri: "spotify:playlist:funkmix".into(),
                    title: "Funk Mix".into(),
                    subtitle: "Vulfpeck, Silk Sonic".into(),
                    kind: ContentKind::Playlist,
                    image_url: String::new(),
                    accent_rgb: [148, 206, 98],
                },
                ShortcutCard {
                    id: "m5".into(),
                    uri: "spotify:playlist:discoverweekly".into(),
                    title: "Discover Weekly".into(),
                    subtitle: "Your weekly mixtape".into(),
                    kind: ContentKind::Playlist,
                    image_url: String::new(),
                    accent_rgb: [210, 96, 152],
                },
            ],
        };

        let home = HomeFeed {
            hero: Some(ShortcutCard {
                id: "hero".into(),
                uri: "spotify:album:duality".into(),
                title: "Duality".into(),
                subtitle: "Luna Li - Album - 13 songs".into(),
                kind: ContentKind::Album,
                image_url: String::new(),
                accent_rgb: [198, 92, 68],
            }),
            shortcuts,
            shelves: vec![made_for_you],
            fetched_epoch_secs: 0,
        };

        let devices = vec![
            ConnectDevice {
                id: "tv-lg-webos".into(),
                name: "LG webOS TV (SpotiRust)".into(),
                kind: "TV".into(),
                is_active: true,
                is_restricted: false,
                volume_percent: 65,
                is_local_tv: true,
            },
            ConnectDevice {
                id: "living-room-bar".into(),
                name: "Living Room Soundbar".into(),
                kind: "Speaker".into(),
                is_active: false,
                is_restricted: false,
                volume_percent: 50,
                is_local_tv: false,
            },
            ConnectDevice {
                id: "pixel-phone".into(),
                name: "Alex's Phone".into(),
                kind: "Smartphone".into(),
                is_active: false,
                is_restricted: false,
                volume_percent: 80,
                is_local_tv: false,
            },
        ];

        let playback = PlaybackState {
            is_playing: true,
            progress_ms: 86_000,
            track: Some(track3.clone()),
            device: Some(devices[0].clone()),
            shuffle: false,
            repeat: RepeatMode::Context,
            volume_percent: 65,
            context: Some(PlaybackContext {
                uri: "spotify:album:preachersdaughter".into(),
                kind: ContentKind::Album,
                title: "Preacher's Daughter".into(),
            }),
            timestamp_ms: 0,
        };

        let lyrics = Lyrics {
            track_id: "t3".into(),
            synced: true,
            instrumental: false,
            source: "LRCLIB".into(),
            lines: vec![
                LyricLine { start_ms: Some(30_000), text: "Give me a moment, let me catch my breath".into() },
                LyricLine { start_ms: Some(55_000), text: "Neon lights reflecting on the wet asphalt".into() },
                LyricLine { start_ms: Some(82_000), text: "The neighbors beating on the walls".into() },
                LyricLine { start_ms: Some(105_000), text: "I do it for my daddy and I do it for Dale".into() },
                LyricLine { start_ms: Some(130_000), text: "Jesus if you're listening let me handle my liquor".into() },
                LyricLine { start_ms: Some(158_000), text: "And Jesus if you're there, why do I feel alone in this room?".into() },
            ],
        };

        let playlists = vec![
            PlaylistSummary {
                id: "p1".into(),
                uri: "spotify:playlist:p1".into(),
                name: "Late Night Drive".into(),
                description: "Synthwave & indie night tracks".into(),
                owner_name: "Alex".into(),
                total_tracks: 42,
                images: Vec::new(),
                collaborative: false,
            },
            PlaylistSummary {
                id: "p2".into(),
                uri: "spotify:playlist:p2".into(),
                name: "Morning Coffee".into(),
                description: "Acoustic & lo-fi".into(),
                owner_name: "Alex".into(),
                total_tracks: 28,
                images: Vec::new(),
                collaborative: false,
            },
            PlaylistSummary {
                id: "p3".into(),
                uri: "spotify:playlist:p3".into(),
                name: "Gym Energy".into(),
                description: "High BPM".into(),
                owner_name: "Spotify".into(),
                total_tracks: 60,
                images: Vec::new(),
                collaborative: false,
            },
            PlaylistSummary {
                id: "p4".into(),
                uri: "spotify:playlist:p4".into(),
                name: "Indie Essentials".into(),
                description: "Fresh indie picks".into(),
                owner_name: "Spotify".into(),
                total_tracks: 50,
                images: Vec::new(),
                collaborative: false,
            },
            PlaylistSummary {
                id: "p5".into(),
                uri: "spotify:playlist:p5".into(),
                name: "Chillwave Sunset".into(),
                description: "Warm analog synths".into(),
                owner_name: "Alex".into(),
                total_tracks: 34,
                images: Vec::new(),
                collaborative: false,
            },
            PlaylistSummary {
                id: "p6".into(),
                uri: "spotify:playlist:p6".into(),
                name: "Focus Flow".into(),
                description: "Instrumental beats".into(),
                owner_name: "Spotify".into(),
                total_tracks: 75,
                images: Vec::new(),
                collaborative: false,
            },
        ];

        let albums = vec![
            AlbumSummary {
                id: "a1".into(),
                uri: "spotify:album:a1".into(),
                name: "Duality".into(),
                artists: vec![ArtistSummary {
                    id: "ar1".into(),
                    uri: "spotify:artist:ar1".into(),
                    name: "Luna Li".into(),
                    }],
                release_date: "2022".into(),
                total_tracks: 13,
                images: Vec::new(),
            },
            AlbumSummary {
                id: "a2".into(),
                uri: "spotify:album:a2".into(),
                name: "Preacher's Daughter".into(),
                artists: vec![ArtistSummary {
                    id: "ar2".into(),
                    uri: "spotify:artist:ar2".into(),
                    name: "Ethel Cain".into(),
                    }],
                release_date: "2022".into(),
                total_tracks: 13,
                images: Vec::new(),
            },
        ];

        let artists = vec![
            ArtistSummary {
                id: "ar1".into(),
                uri: "spotify:artist:ar1".into(),
                name: "Luna Li".into(),
            },
            ArtistSummary {
                id: "ar2".into(),
                uri: "spotify:artist:ar2".into(),
                name: "Ethel Cain".into(),
            },
        ];

        let shows = vec![ShowSummary {
            id: "sh1".into(),
            uri: "spotify:show:sh1".into(),
            name: "Today, Explained".into(),
            publisher: "Vox".into(),
            description: "Daily news explainer".into(),
            total_episodes: 420,
            images: Vec::new(),
        }];

        let search_results = SearchResults {
            query: "LUNA".into(),
            tracks: vec![track1.clone(), track2.clone(), track3.clone(), track4.clone(), track5.clone(), track6.clone()],
            artists: artists.clone(),
            albums: albums.clone(),
            playlists: playlists.clone(),
            shows: Vec::new(),
            total_tracks: 3,
        };

        let radio = RadioStation {
            seed_uri: track3.uri.clone(),
            title: "American Teenager Radio".into(),
            subtitle: "With Ethel Cain, Luna Li, Alvvays and more".into(),
            image_url: String::new(),
            tracks: vec![track3.clone(), track1.clone(), track4.clone(), track5.clone(), track6.clone()],
        };

        let jam = JamSession {
            session_id: "jam-tv-8821".into(),
            host_name: "Alex".into(),
            join_url: "https://spotify.link/jam/tv-spotirust-8821".into(),
            guests: vec![
                JamGuest { id: "g1".into(), display_name: "Alex (Host)".into(), is_host: true },
                JamGuest { id: "g2".into(), display_name: "Maya".into(), is_host: false },
                JamGuest { id: "g3".into(), display_name: "Daniel".into(), is_host: false },
            ],
            allow_guest_volume: true,
            active: true,
        };

        let mut st = Self {
            screen,
            history: Vec::new(),
            focus: Self::default_focus_for(screen),
            user: UserProfile {
                id: "alex".into(),
                display_name: "Alex".into(),
                country: "MD".into(),
                product: "premium".into(),
                avatar_url: String::new(),
            },
            home,
            playback,
            lyrics,
            queue_up_next: vec![track4, track5, track6, track1.clone(), track2.clone()],
            library_tab: LibraryTab::Playlists,
            liked_tracks: vec![track1, track2, track3],
            playlists,
            albums,
            artists,
            shows,
            search_query: "LUNA".into(),
            search_results,
            search_gen: SearchGeneration::new(),
            search_pending: false,
            search_kb_ru: false,
            search_filter: SearchFilter::All,
            radio,
            jam,
            show_jam_guests: false,
            devices,
            login_auth_url: "https://accounts.spotify.com/authorize?client_id=spotirust_tv&response_type=code".into(),
            login_pairing_url: "http://192.168.1.42:8989/".into(),
            client_id_status: "Client ID Verified (PKCE Ready)".into(),
            audio_quality_badge: "AAC 320 kbps | ReplayGain -2.4 dB".into(),
            status_message: None,
            status_expires_ms: 0,
            offline: false,
            rate_limit_until_ms: 0,
            scroll_y: 0.0,
            target_scroll_y: 0.0,
        };
        if screen == ScreenId::Lyrics {
            st.focus = FocusZone::LyricsLine(2);
        }
        st
    }
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

fn sample_track(
    id: &str,
    name: &str,
    artist: &str,
    album: &str,
    duration_ms: u32,
    liked: bool,
) -> Track {
    Track {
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
            artists: Vec::new(),
            release_date: "2024".into(),
            total_tracks: 12,
            images: Vec::new(),
        },
        duration_ms,
        explicit: false,
        is_playable: true,
        preview_url: None,
        track_number: 1,
        liked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_production_ui_state_new_is_clean_without_demo_stubs() {
        let st = UiState::new();
        assert_eq!(st.screen, ScreenId::Login);
        assert_eq!(st.focus, FocusZone::LoginActions(0));
        assert!(st.user.display_name.is_empty());
        assert!(st.playback.track.is_none());
        assert!(st.home.shortcuts.is_empty());
        assert!(st.home.shelves.is_empty());
        assert!(st.devices.is_empty());
        assert!(st.queue_up_next.is_empty());
        assert!(st.liked_tracks.is_empty());
        assert!(st.playlists.is_empty());
        assert!(st.search_query.is_empty());
    }

    #[test]
    fn test_search_keyboard_digits_ru_layout_and_filters() {
        let mut st = UiState::demo_for_screen(ScreenId::Search);
        st.search_query.clear();
        st.focus = FocusZone::SearchKeyboard(3, 4); // 'Z'
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::SearchLangToggle);

        // Toggle to Russian layout
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(st.search_kb_ru);

        // Type Cyrillic 'А' at (0, 0)
        st.focus = FocusZone::SearchKeyboard(0, 0);
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.search_query, "А");

        // Navigate down to digits 0..9 and type '9'
        st.focus = FocusZone::SearchDigits(0);
        for _ in 0..9 {
            st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        }
        assert_eq!(st.focus, FocusZone::SearchDigits(9));
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.search_query, "А9");

        // Direct hardware digit key on Search screen
        st.handle_event(PlatformEvent::Key(RemoteKey::Digit(5)));
        assert_eq!(st.search_query, "А95");

        // Navigate across search filters
        st.focus = FocusZone::SearchFilter(0);
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::SearchFilter(1));
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.search_filter, SearchFilter::Tracks);
    }

    #[test]
    fn test_library_4_column_grid_and_now_playing_visual_order() {
        let mut st = UiState::demo_for_screen(ScreenId::Library);
        st.focus = FocusZone::LibraryGrid(0);
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::LibraryGrid(4));
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::LibraryTabs(1));

        let mut np = UiState::demo_for_screen(ScreenId::NowPlaying);
        assert_eq!(np.focus, FocusZone::NowPlayingControls(1)); // Play/Pause
        np.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(np.focus, FocusZone::NowPlayingControls(0)); // Prev
        np.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(np.focus, FocusZone::NowPlayingControls(3)); // Shuffle
        np.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(np.focus, FocusZone::NowPlayingControls(5)); // Like
    }

    #[test]
    fn test_all_10_screens_dpad_no_panic_or_oob() {
        for &screen in &ScreenId::ALL {
            let mut st = UiState::demo_for_screen(screen);
            for key in [
                RemoteKey::Up,
                RemoteKey::Down,
                RemoteKey::Left,
                RemoteKey::Right,
                RemoteKey::Right,
                RemoteKey::Down,
                RemoteKey::Up,
                RemoteKey::Left,
            ] {
                let _ = st.handle_event(PlatformEvent::Key(key));
            }
        }
    }

    #[test]
    fn test_status_rate_limit_and_offline_helpers() {
        let mut st = UiState::new();
        st.set_rate_limited(10, 1000);
        assert!(st.is_rate_limited(5000));
        assert!(!st.is_rate_limited(11_000));
        st.clear_expired_status(12_000);
        assert!(st.status_message.is_none());

        st.set_offline(true, 12_000);
        assert!(st.offline);
        assert!(st.status_message.is_some());
        st.set_offline(false, 15_000);
        assert!(!st.offline);
        assert_eq!(st.status_message.as_deref(), Some("Connection restored"));
    }

    #[test]
    fn test_now_playing_radio_emits_single_start_radio_without_duplicate_navigate() {
        let mut st = UiState::demo_for_screen(ScreenId::NowPlaying);
        st.focus = FocusZone::NowPlayingControls(8);
        let actions = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::Radio);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], UiAction::StartRadio(_)));
    }

    #[test]
    fn test_login_secondary_action_stays_on_login_and_toggles_language() {
        let mut st = UiState::new();
        assert_eq!(st.screen, ScreenId::Login);
        st.focus = FocusZone::LoginActions(1);
        let actions = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::Login);
        assert_eq!(actions, vec![UiAction::ToggleLanguage]);
    }

    #[test]
    fn test_spotifast_left_sidebar_6_items_navigation() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        assert_eq!(st.focus, FocusZone::Shortcuts(0));

        // Left from leftmost column of Home enters sidebar item 0 (Home)
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::TopNav(0));

        // Down steps through all 6 sidebar items (0..=5)
        for expected in 1..=5 {
            st.handle_event(PlatformEvent::Key(RemoteKey::Down));
            assert_eq!(st.focus, FocusZone::TopNav(expected));
        }
        // Clamped at item 5 (Devices)
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::TopNav(5));

        // Enter on TopNav(5) navigates to Devices
        let acts = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::Devices);
        assert_eq!(acts, vec![UiAction::Navigate(ScreenId::Devices)]);

        // Left from Devices list returns to sidebar index 5
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::TopNav(5));

        // Up to TopNav(3) (Radio) and Enter
        st.handle_event(PlatformEvent::Key(RemoteKey::Up));
        st.handle_event(PlatformEvent::Key(RemoteKey::Up));
        assert_eq!(st.focus, FocusZone::TopNav(3));
        st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert_eq!(st.screen, ScreenId::Radio);

        // Left from RadioActions(0) enters sidebar index 3, Right returns to Radio body
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::TopNav(3));
        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::RadioActions(0));
    }
}
