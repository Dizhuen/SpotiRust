//! Russian and English localization for all 10 SpotiRust TV screens.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

impl Default for Lang {
    fn default() -> Self {
        Lang::Ru
    }
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Ru => "ru",
            Lang::En => "en",
        }
    }

    pub fn from_code(code: &str) -> Self {
        let b = code.trim().as_bytes();
        if b.len() >= 2 && b[0].eq_ignore_ascii_case(&b'e') && b[1].eq_ignore_ascii_case(&b'n') {
            Lang::En
        } else {
            Lang::Ru
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Lang::Ru => Lang::En,
            Lang::En => Lang::Ru,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Lang::Ru => "Русский",
            Lang::En => "English",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Strings {
    // 1. Navigation / Rail
    pub nav_home: &'static str,
    pub nav_search: &'static str,
    pub nav_library: &'static str,
    pub nav_now_playing: &'static str,
    pub nav_lyrics: &'static str,
    pub nav_queue: &'static str,
    pub nav_devices: &'static str,
    pub nav_jam: &'static str,
    pub nav_radio: &'static str,
    pub nav_settings: &'static str,

    // 2. Home Screen
    pub home_greeting_morning: &'static str,
    pub home_greeting_day: &'static str,
    pub home_greeting_evening: &'static str,
    pub home_recently_played: &'static str,
    pub home_made_for_you: &'static str,
    pub home_your_playlists: &'static str,
    pub home_new_releases: &'static str,
    pub home_featured: &'static str,
    pub home_play_now: &'static str,

    // 3. Search Screen
    pub search_title: &'static str,
    pub search_placeholder: &'static str,
    pub search_tracks: &'static str,
    pub search_artists: &'static str,
    pub search_albums: &'static str,
    pub search_playlists: &'static str,
    pub search_shows: &'static str,
    pub search_no_results: &'static str,
    pub search_clear: &'static str,
    pub search_backspace: &'static str,
    pub search_space: &'static str,

    // 4. Library / Liked Songs
    pub library_title: &'static str,
    pub library_liked_songs: &'static str,
    pub library_playlists: &'static str,
    pub library_albums: &'static str,
    pub library_artists: &'static str,
    pub library_podcasts: &'static str,
    pub library_empty: &'static str,

    // 5. Playlist / Album / Artist Detail
    pub detail_play: &'static str,
    pub detail_shuffle: &'static str,
    pub detail_save: &'static str,
    pub detail_saved: &'static str,
    pub detail_start_radio: &'static str,
    pub detail_tracks_count: &'static str,
    pub artist_top_tracks: &'static str,
    pub artist_albums: &'static str,
    pub artist_related: &'static str,
    pub artist_follow: &'static str,
    pub artist_following: &'static str,

    // 6. Now Playing
    pub player_playing_from: &'static str,
    pub player_nothing_playing: &'static str,
    pub player_shuffle_on: &'static str,
    pub player_shuffle_off: &'static str,
    pub player_repeat_off: &'static str,
    pub player_repeat_context: &'static str,
    pub player_repeat_track: &'static str,
    pub player_like_added: &'static str,
    pub player_like_removed: &'static str,
    pub player_volume: &'static str,
    pub player_explicit: &'static str,

    // 7. Lyrics Screen
    pub lyrics_title: &'static str,
    pub lyrics_loading: &'static str,
    pub lyrics_unavailable: &'static str,
    pub lyrics_instrumental: &'static str,
    pub lyrics_unsynced_hint: &'static str,
    pub lyrics_sync_btn: &'static str,

    // 8. Queue Screen
    pub queue_title: &'static str,
    pub queue_now_playing: &'static str,
    pub queue_up_next: &'static str,
    pub queue_empty: &'static str,
    pub queue_added_toast: &'static str,

    // 9. Connect / Devices & Jam Screen
    pub devices_title: &'static str,
    pub devices_current: &'static str,
    pub devices_select_hint: &'static str,
    pub devices_refresh: &'static str,
    pub devices_none: &'static str,
    pub devices_local_tv: &'static str,
    pub jam_title: &'static str,
    pub jam_start: &'static str,
    pub jam_leave: &'static str,
    pub jam_scan_qr: &'static str,
    pub jam_guests: &'static str,
    pub jam_allow_volume: &'static str,

    // 10. Settings & Auth/Pairing
    pub settings_title: &'static str,
    pub settings_account: &'static str,
    pub settings_sign_in: &'static str,
    pub settings_sign_out: &'static str,
    pub settings_language: &'static str,
    pub settings_audio_quality: &'static str,
    pub settings_normalize_volume: &'static str,
    pub settings_autoplay: &'static str,
    pub settings_device_name: &'static str,
    pub settings_about: &'static str,
    pub auth_title: &'static str,
    pub auth_scan_qr: &'static str,
    pub auth_enter_code: &'static str,
    pub auth_waiting: &'static str,
    pub auth_expired: &'static str,
    pub auth_retry: &'static str,

    // Common
    pub common_on: &'static str,
    pub common_off: &'static str,
    pub common_loading: &'static str,
    pub common_error: &'static str,
    pub common_back: &'static str,
    pub common_ok: &'static str,

    // Extended UI / Player / Crossfade / Toasts
    pub player_up_next_badge: &'static str,
    pub player_choose_to_play: &'static str,
    pub player_scrub_hint: &'static str,
    pub player_like: &'static str,
    pub player_liked: &'static str,
    pub player_shuffle: &'static str,
    pub player_prev: &'static str,
    pub player_play: &'static str,
    pub player_pause: &'static str,
    pub player_next: &'static str,
    pub player_repeat: &'static str,
    pub settings_crossfade: &'static str,
    pub collection_empty: &'static str,
    pub lyrics_tap_to_seek: &'static str,
    pub status_session_expired: &'static str,
    pub status_offline: &'static str,
    pub status_signed_in: &'static str,
    pub status_signed_out: &'static str,
    pub status_tv_ready: &'static str,
    pub status_no_liked_yet: &'static str,

    // Artist Page extended labels
    pub artist_label: &'static str,
    pub artist_popular: &'static str,
    pub artist_discography: &'static str,
    pub artist_singles: &'static str,
    pub artist_appears_on: &'static str,
    pub artist_followers: &'static str,
    pub artist_all: &'static str,

    // Track Context Menu
    pub menu_track_options: &'static str,
    pub menu_play_next: &'static str,
    pub menu_add_to_queue: &'static str,
    pub menu_save_liked: &'static str,
    pub menu_remove_liked: &'static str,
    pub menu_add_to_playlist: &'static str,
    pub menu_remove_from_playlist: &'static str,
    pub menu_go_to_artist: &'static str,
    pub menu_go_to_album: &'static str,
    pub menu_track_radio: &'static str,
    pub menu_choose_playlist: &'static str,
    pub menu_cancel: &'static str,
    pub menu_hold_hint: &'static str,
}

pub const RU: Strings = Strings {
    nav_home: "Главная",
    nav_search: "Поиск",
    nav_library: "Медиатека",
    nav_now_playing: "Сейчас играет",
    nav_lyrics: "Текст песни",
    nav_queue: "Очередь",
    nav_devices: "Устройства",
    nav_jam: "Джем",
    nav_radio: "Радио",
    nav_settings: "Настройки",

    home_greeting_morning: "Доброе утро",
    home_greeting_day: "Добрый день",
    home_greeting_evening: "Добрый вечер",
    home_recently_played: "Недавно прослушано",
    home_made_for_you: "Сделано для вас",
    home_your_playlists: "Ваши плейлисты",
    home_new_releases: "Новые релизы",
    home_featured: "Популярные подборки",
    home_play_now: "Слушать",

    search_title: "Поиск",
    search_placeholder: "Треки, исполнители, альбомы...",
    search_tracks: "Треки",
    search_artists: "Исполнители",
    search_albums: "Альбомы",
    search_playlists: "Плейлисты",
    search_shows: "Подкасты",
    search_no_results: "Ничего не найдено",
    search_clear: "Очистить",
    search_backspace: "Стереть",
    search_space: "Пробел",

    library_title: "Моя медиатека",
    library_liked_songs: "Любимые треки",
    library_playlists: "Плейлисты",
    library_albums: "Альбомы",
    library_artists: "Исполнители",
    library_podcasts: "Подкасты",
    library_empty: "Здесь пока пусто",

    detail_play: "Воспроизвести",
    detail_shuffle: "Перемешать",
    detail_save: "Сохранить",
    detail_saved: "Сохранено",
    detail_start_radio: "Запустить радио",
    detail_tracks_count: "треков",
    artist_top_tracks: "Популярные треки",
    artist_albums: "Альбомы",
    artist_related: "Похожие исполнители",
    artist_follow: "Подписаться",
    artist_following: "Вы подписаны",

    player_playing_from: "Источник:",
    player_nothing_playing: "Сейчас ничего не играет",
    player_shuffle_on: "Перемешивание: Вкл.",
    player_shuffle_off: "Перемешивание: Выкл.",
    player_repeat_off: "Повтор: Выкл.",
    player_repeat_context: "Повтор: Все",
    player_repeat_track: "Повтор: Трек",
    player_like_added: "Добавлено в Любимые треки",
    player_like_removed: "Удалено из Любимых треков",
    player_volume: "Громкость",
    player_explicit: "E",

    lyrics_title: "Текст песни",
    lyrics_loading: "Загрузка текста...",
    lyrics_unavailable: "Текст для этого трека недоступен",
    lyrics_instrumental: "Инструментальная композиция",
    lyrics_unsynced_hint: "Синхронизация недоступна",
    lyrics_sync_btn: "Синхронизировать",

    queue_title: "Очередь воспроизведения",
    queue_now_playing: "Сейчас играет",
    queue_up_next: "Далее в очереди",
    queue_empty: "Очередь пуста",
    queue_added_toast: "Добавлено в очередь",

    devices_title: "Устройства Spotify Connect",
    devices_current: "Текущее устройство",
    devices_select_hint: "Выберите устройство для воспроизведения",
    devices_refresh: "Обновить список",
    devices_none: "Активные устройства не найдены",
    devices_local_tv: "Этот телевизор",
    jam_title: "Spotify Джем",
    jam_start: "Начать Джем",
    jam_leave: "Завершить Джем",
    jam_scan_qr: "Сканируйте QR-код с телефона, чтобы присоединиться",
    jam_guests: "Участники",
    jam_allow_volume: "Разрешить гостям управлять громкостью",

    settings_title: "Настройки",
    settings_account: "Аккаунт",
    settings_sign_in: "Войти в Spotify",
    settings_sign_out: "Выйти из аккаунта",
    settings_language: "Язык интерфейса",
    settings_audio_quality: "Качество звука",
    settings_normalize_volume: "Нормализация громкости",
    settings_autoplay: "Автовоспроизведение",
    settings_device_name: "Имя устройства",
    settings_about: "О приложении SpotiRust",
    auth_title: "Вход в Spotify",
    auth_scan_qr: "Отсканируйте QR-код камерой телефона",
    auth_enter_code: "Или откройте ссылку и введите код:",
    auth_waiting: "Ожидание подтверждения...",
    auth_expired: "Сессия входа истекла",
    auth_retry: "Повторить",

    common_on: "Вкл.",
    common_off: "Выкл.",
    common_loading: "Загрузка...",
    common_error: "Ошибка",
    common_back: "Назад",
    common_ok: "ОК",

    player_up_next_badge: "ДАЛЕЕ",
    player_choose_to_play: "Выберите трек для воспроизведения",
    player_scrub_hint: "ВЛЕВО −10с  ·  ВПРАВО +10с",
    player_like: "Нравится",
    player_liked: "В любимых",
    player_shuffle: "Перемешать",
    player_prev: "Назад",
    player_play: "Играть",
    player_pause: "Пауза",
    player_next: "Далее",
    player_repeat: "Повтор",
    settings_crossfade: "Плавный переход",
    collection_empty: "В этой коллекции пока нет треков",
    lyrics_tap_to_seek: "Нажмите на строку для перемотки",
    status_session_expired: "Сессия истекла. Войдите в аккаунт снова.",
    status_offline: "Нет сети — проверьте подключение ТВ",
    status_signed_in: "Вход в Spotify выполнен",
    status_signed_out: "Выход из аккаунта выполнен",
    status_tv_ready: "Звук ТВ готов",
    status_no_liked_yet: "Любимые треки ещё загружаются",

    artist_label: "Исполнитель",
    artist_popular: "Популярное",
    artist_discography: "Дискография",
    artist_singles: "Синглы и EP",
    artist_appears_on: "Участвует в",
    artist_followers: "подписчиков",
    artist_all: "Все",

    menu_track_options: "Действия с треком",
    menu_play_next: "Воспроизвести следующим",
    menu_add_to_queue: "Добавить в очередь",
    menu_save_liked: "Добавить в Любимые",
    menu_remove_liked: "Удалить из Любимых",
    menu_add_to_playlist: "Добавить в плейлист",
    menu_remove_from_playlist: "Удалить из плейлиста",
    menu_go_to_artist: "Перейти к исполнителю",
    menu_go_to_album: "Перейти к альбому",
    menu_track_radio: "Перейти к радио по треку",
    menu_choose_playlist: "Выберите плейлист",
    menu_cancel: "Отмена",
    menu_hold_hint: "Удерживайте OK для меню",
};

pub const EN: Strings = Strings {
    nav_home: "Home",
    nav_search: "Search",
    nav_library: "Your Library",
    nav_now_playing: "Now Playing",
    nav_lyrics: "Lyrics",
    nav_queue: "Queue",
    nav_devices: "Devices",
    nav_jam: "Jam",
    nav_radio: "Radio",
    nav_settings: "Settings",

    home_greeting_morning: "Good morning",
    home_greeting_day: "Good afternoon",
    home_greeting_evening: "Good evening",
    home_recently_played: "Recently played",
    home_made_for_you: "Made for you",
    home_your_playlists: "Your playlists",
    home_new_releases: "New releases",
    home_featured: "Featured",
    home_play_now: "Play now",

    search_title: "Search",
    search_placeholder: "Tracks, artists, albums...",
    search_tracks: "Tracks",
    search_artists: "Artists",
    search_albums: "Albums",
    search_playlists: "Playlists",
    search_shows: "Podcasts",
    search_no_results: "No results found",
    search_clear: "Clear",
    search_backspace: "Delete",
    search_space: "Space",

    library_title: "Your Library",
    library_liked_songs: "Liked Songs",
    library_playlists: "Playlists",
    library_albums: "Albums",
    library_artists: "Artists",
    library_podcasts: "Podcasts",
    library_empty: "Nothing here yet",

    detail_play: "Play",
    detail_shuffle: "Shuffle",
    detail_save: "Save",
    detail_saved: "Saved",
    detail_start_radio: "Start Radio",
    detail_tracks_count: "tracks",
    artist_top_tracks: "Popular",
    artist_albums: "Albums",
    artist_related: "Fans also like",
    artist_follow: "Follow",
    artist_following: "Following",

    player_playing_from: "Playing from:",
    player_nothing_playing: "Nothing is playing right now",
    player_shuffle_on: "Shuffle: On",
    player_shuffle_off: "Shuffle: Off",
    player_repeat_off: "Repeat: Off",
    player_repeat_context: "Repeat: All",
    player_repeat_track: "Repeat: Track",
    player_like_added: "Added to Liked Songs",
    player_like_removed: "Removed from Liked Songs",
    player_volume: "Volume",
    player_explicit: "E",

    lyrics_title: "Lyrics",
    lyrics_loading: "Loading lyrics...",
    lyrics_unavailable: "Lyrics unavailable for this track",
    lyrics_instrumental: "Instrumental track",
    lyrics_unsynced_hint: "Synced lyrics unavailable",
    lyrics_sync_btn: "Sync",

    queue_title: "Play Queue",
    queue_now_playing: "Now Playing",
    queue_up_next: "Next Up",
    queue_empty: "Queue is empty",
    queue_added_toast: "Added to queue",

    devices_title: "Spotify Connect Devices",
    devices_current: "Current device",
    devices_select_hint: "Select a device to transfer playback",
    devices_refresh: "Refresh devices",
    devices_none: "No active devices found",
    devices_local_tv: "This TV",
    jam_title: "Spotify Jam",
    jam_start: "Start a Jam",
    jam_leave: "End Jam",
    jam_scan_qr: "Scan QR code with your phone to join",
    jam_guests: "Participants",
    jam_allow_volume: "Let guests control volume",

    settings_title: "Settings",
    settings_account: "Account",
    settings_sign_in: "Sign in to Spotify",
    settings_sign_out: "Sign out",
    settings_language: "Language",
    settings_audio_quality: "Audio quality",
    settings_normalize_volume: "Normalize volume",
    settings_autoplay: "Autoplay",
    settings_device_name: "Device name",
    settings_about: "About SpotiRust",
    auth_title: "Sign in to Spotify",
    auth_scan_qr: "Scan the QR code with your phone camera",
    auth_enter_code: "Or open the link and enter code:",
    auth_waiting: "Waiting for authorization...",
    auth_expired: "Sign-in session expired",
    auth_retry: "Try again",

    common_on: "On",
    common_off: "Off",
    common_loading: "Loading...",
    common_error: "Error",
    common_back: "Back",
    common_ok: "OK",

    player_up_next_badge: "UP NEXT",
    player_choose_to_play: "Choose something to play on your TV",
    player_scrub_hint: "LEFT −10s  ·  RIGHT +10s",
    player_like: "Like",
    player_liked: "Liked",
    player_shuffle: "Shuffle",
    player_prev: "Previous",
    player_play: "Play",
    player_pause: "Pause",
    player_next: "Next",
    player_repeat: "Repeat",
    settings_crossfade: "Crossfade",
    collection_empty: "No tracks in this collection",
    lyrics_tap_to_seek: "Click any line to seek",
    status_session_expired: "Session expired. Please sign in again.",
    status_offline: "Offline — check TV network connection",
    status_signed_in: "Signed in to Spotify",
    status_signed_out: "Signed out of Spotify",
    status_tv_ready: "LG TV Audio Ready",
    status_no_liked_yet: "Liked Songs are still loading",

    artist_label: "Artist",
    artist_popular: "Popular",
    artist_discography: "Discography",
    artist_singles: "Singles & EPs",
    artist_appears_on: "Appears On",
    artist_followers: "followers",
    artist_all: "All",

    menu_track_options: "Track options",
    menu_play_next: "Play next",
    menu_add_to_queue: "Add to queue",
    menu_save_liked: "Save to Liked Songs",
    menu_remove_liked: "Remove from Liked Songs",
    menu_add_to_playlist: "Add to playlist",
    menu_remove_from_playlist: "Remove from playlist",
    menu_go_to_artist: "Go to artist",
    menu_go_to_album: "Go to album",
    menu_track_radio: "Go to song radio",
    menu_choose_playlist: "Choose a playlist",
    menu_cancel: "Cancel",
    menu_hold_hint: "Hold OK for options",
};

pub fn strings(lang: Lang) -> &'static Strings {
    match lang {
        Lang::Ru => &RU,
        Lang::En => &EN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lang_roundtrip_and_strings() {
        assert_eq!(Lang::from_code("ru-RU"), Lang::Ru);
        assert_eq!(Lang::from_code("en_US"), Lang::En);
        assert_eq!(Lang::Ru.toggle(), Lang::En);
        assert_eq!(strings(Lang::Ru).nav_home, "Главная");
        assert_eq!(strings(Lang::En).nav_home, "Home");
        assert_eq!(Lang::from_code(""), Lang::Ru);
        assert_eq!(Lang::from_code("  EN-gb "), Lang::En);
    }

    #[test]
    fn test_all_i18n_strings_non_empty() {
        for lang in [Lang::Ru, Lang::En] {
            let s = strings(lang);
            let all = [
                s.nav_home, s.nav_search, s.nav_library, s.nav_now_playing, s.nav_lyrics,
                s.nav_queue, s.nav_devices, s.nav_jam, s.nav_radio, s.nav_settings,
                s.home_greeting_morning, s.home_greeting_day, s.home_greeting_evening,
                s.home_recently_played, s.home_made_for_you, s.home_your_playlists,
                s.home_new_releases, s.home_featured, s.home_play_now,
                s.search_title, s.search_placeholder, s.search_tracks, s.search_artists,
                s.search_albums, s.search_playlists, s.search_shows, s.search_no_results,
                s.search_clear, s.search_backspace, s.search_space,
                s.library_title, s.library_liked_songs, s.library_playlists, s.library_albums,
                s.library_artists, s.library_podcasts, s.library_empty,
                s.detail_play, s.detail_shuffle, s.detail_save, s.detail_saved,
                s.detail_start_radio, s.detail_tracks_count, s.artist_top_tracks,
                s.artist_albums, s.artist_related, s.artist_follow, s.artist_following,
                s.player_playing_from, s.player_nothing_playing, s.player_shuffle_on,
                s.player_shuffle_off, s.player_repeat_off, s.player_repeat_context,
                s.player_repeat_track, s.player_like_added, s.player_like_removed,
                s.player_volume, s.player_explicit,
                s.lyrics_title, s.lyrics_loading, s.lyrics_unavailable,
                s.lyrics_instrumental, s.lyrics_unsynced_hint, s.lyrics_sync_btn,
                s.queue_title, s.queue_now_playing, s.queue_up_next,
                s.queue_empty, s.queue_added_toast,
                s.devices_title, s.devices_current, s.devices_select_hint,
                s.devices_refresh, s.devices_none, s.devices_local_tv,
                s.jam_title, s.jam_start, s.jam_leave, s.jam_scan_qr,
                s.jam_guests, s.jam_allow_volume,
                s.settings_title, s.settings_account, s.settings_sign_in,
                s.settings_sign_out, s.settings_language, s.settings_audio_quality,
                s.settings_normalize_volume, s.settings_autoplay, s.settings_device_name,
                s.settings_about, s.auth_title, s.auth_scan_qr, s.auth_enter_code,
                s.auth_waiting, s.auth_expired, s.auth_retry,
                s.common_on, s.common_off, s.common_loading, s.common_error,
                s.common_back, s.common_ok,
                s.artist_label, s.artist_popular, s.artist_discography, s.artist_singles,
                s.artist_appears_on, s.artist_followers, s.artist_all,
                s.menu_track_options, s.menu_play_next, s.menu_add_to_queue,
                s.menu_save_liked, s.menu_remove_liked, s.menu_add_to_playlist,
                s.menu_remove_from_playlist, s.menu_go_to_artist, s.menu_go_to_album,
                s.menu_track_radio, s.menu_choose_playlist, s.menu_cancel, s.menu_hold_hint,
            ];
            for entry in all {
                assert!(!entry.trim().is_empty(), "empty i18n string for {:?}", lang);
            }
        }
    }
}
