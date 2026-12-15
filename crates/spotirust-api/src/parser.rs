//! Resilient zero-dependency JSON parsers mapping Spotify Web API payloads
//! into `spotirust_core::models` types.
//!
//! Handles missing/null fields gracefully, filters null playlists/episodes in search
//! results (Spotifast pattern), and supports both classic `track` and 2026
//! `/playlists/{id}/items` `item` field shapes.

use spotirust_core::json::JsonValue;
use spotirust_core::models::{
    AlbumSummary, ArtistProfile, ArtistSummary, ConnectDevice, ContentKind, EpisodeSummary,
    FullSearchResults, ImageRef, PlayHistoryEntry, PlaybackContext, PlaybackState, PlaylistSummary,
    PositionedItem, RepeatMode, SearchPage, SearchResults, ShowSummary, Track, UserProfile,
};

#[inline]
fn opt_str<'a>(val: &'a JsonValue, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
}

#[inline]
fn str_field(val: &JsonValue, key: &str) -> String {
    match val.get(key).and_then(JsonValue::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => String::new(),
    }
}

fn u32_field(val: &JsonValue, key: &str) -> u32 {
    val.get(key)
        .and_then(JsonValue::as_u64)
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

fn u64_field(val: &JsonValue, key: &str) -> u64 {
    val.get(key).and_then(JsonValue::as_u64).unwrap_or(0)
}

fn bool_field(val: &JsonValue, key: &str) -> bool {
    val.get(key).and_then(JsonValue::as_bool).unwrap_or(false)
}

pub fn parse_images(val: Option<&JsonValue>) -> Vec<ImageRef> {
    let arr = match val.and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let url = match opt_str(item, "url") {
            Some(u) => u,
            None => continue,
        };
        out.push(ImageRef {
            url: url.to_string(),
            width: u32_field(item, "width"),
            height: u32_field(item, "height"),
        });
    }
    out
}

pub fn parse_artist_summary(val: &JsonValue) -> Option<ArtistSummary> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let name = opt_str(val, "name");
    let id = opt_str(val, "id");
    if name.is_none() && id.is_none() {
        return None;
    }
    Some(ArtistSummary {
        id: id.map(String::from).unwrap_or_default(),
        uri: str_field(val, "uri"),
        name: name.map(String::from).unwrap_or_default(),
    })
}

pub fn parse_artist_profile(val: &JsonValue) -> Option<ArtistProfile> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let name_str = opt_str(val, "name");
    let id_str = opt_str(val, "id");
    if name_str.is_none() && id_str.is_none() {
        return None;
    }
    let name = name_str.map(String::from).unwrap_or_default();
    let id = id_str.map(String::from).unwrap_or_default();
    let uri = str_field(val, "uri");
    let genres = val
        .get("genres")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let followers = val
        .path(&["followers", "total"])
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let popularity = val
        .get("popularity")
        .and_then(JsonValue::as_u64)
        .map(|n| n.min(100) as u8)
        .unwrap_or(0);
    Some(ArtistProfile {
        id,
        uri,
        name,
        images: parse_images(val.get("images")),
        genres,
        followers,
        popularity,
    })
}

pub fn parse_artists(val: Option<&JsonValue>) -> Vec<ArtistSummary> {
    let arr = match val.and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(a) = parse_artist_summary(item) {
            out.push(a);
        }
    }
    out
}

pub fn parse_album_summary(val: &JsonValue) -> Option<AlbumSummary> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id = opt_str(val, "id");
    let name = opt_str(val, "name");
    if id.is_none() && name.is_none() {
        return None;
    }
    Some(AlbumSummary {
        id: id.map(String::from).unwrap_or_default(),
        uri: str_field(val, "uri"),
        name: name.map(String::from).unwrap_or_default(),
        release_date: str_field(val, "release_date"),
        total_tracks: u32_field(val, "total_tracks"),
        images: parse_images(val.get("images")),
        artists: parse_artists(val.get("artists")),
    })
}

pub fn parse_track(val: &JsonValue) -> Option<Track> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id_str = opt_str(val, "id");
    let name_str = opt_str(val, "name");
    let uri_str = opt_str(val, "uri");
    if id_str.is_none() && name_str.is_none() && uri_str.is_none() {
        return None;
    }
    let id = id_str.map(String::from).unwrap_or_default();
    let name = name_str.map(String::from).unwrap_or_default();
    let uri = uri_str.map(String::from).unwrap_or_default();
    let is_episode = val.get("type").and_then(JsonValue::as_str) == Some("episode")
        || uri.starts_with("spotify:episode:");

    let (artists, album) = if is_episode {
        let show = val.get("show");
        let show_id = show.map(|s| str_field(s, "id")).unwrap_or_default();
        let show_uri = show.map(|s| str_field(s, "uri")).unwrap_or_default();
        let show_name = show.map(|s| str_field(s, "name")).unwrap_or_default();
        let show_publisher = show.map(|s| str_field(s, "publisher")).unwrap_or_default();
        let total_episodes = show.map(|s| u32_field(s, "total_episodes")).unwrap_or(0);
        let mut images = parse_images(val.get("images"));
        if images.is_empty() {
            images = parse_images(show.and_then(|s| s.get("images")));
        }
        let artist_label = if !show_publisher.is_empty() {
            show_publisher
        } else {
            show_name.clone()
        };
        let ep_artists = if !artist_label.is_empty() {
            vec![ArtistSummary {
                id: show_id.clone(),
                uri: show_uri.clone(),
                name: artist_label,
            }]
        } else {
            parse_artists(val.get("artists"))
        };
        let ep_album = AlbumSummary {
            id: show_id,
            uri: show_uri,
            name: show_name,
            release_date: str_field(val, "release_date"),
            total_tracks: total_episodes,
            images,
            artists: Vec::new(),
        };
        (ep_artists, ep_album)
    } else {
        let album = val
            .get("album")
            .and_then(parse_album_summary)
            .unwrap_or_default();
        (parse_artists(val.get("artists")), album)
    };

    let is_local = bool_field(val, "is_local") || uri.starts_with("spotify:local:");
    let is_playable = if is_local {
        false
    } else {
        val.get("is_playable")
            .and_then(JsonValue::as_bool)
            .unwrap_or(!id.is_empty() || !uri.is_empty())
    };
    let preview_url = val
        .get("preview_url")
        .or_else(|| val.get("audio_preview_url"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    Some(Track {
        id,
        uri,
        name,
        artists,
        album,
        duration_ms: u32_field(val, "duration_ms"),
        explicit: bool_field(val, "explicit"),
        is_playable,
        preview_url,
        track_number: u32_field(val, "track_number"),
        liked: false,
    })
}

/// Parses a playlist item wrapper (`{"track": {...}}` or 2026 `{"item": {...}}`).
pub fn parse_playlist_track_item(val: &JsonValue) -> Option<Track> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let wrapper_local = bool_field(val, "is_local");
    let inner = match val.get("item") {
        Some(it) if !matches!(it, JsonValue::Null) => it,
        _ => match val.get("track") {
            Some(t) if !matches!(t, JsonValue::Null) => t,
            _ => return None,
        },
    };
    let mut track = parse_track(inner)?;
    if wrapper_local {
        track.is_playable = false;
    }
    Some(track)
}

/// Parses a playlist page's `items` array while capturing each item's raw 0-based position
/// (`base_offset + raw_index`) BEFORE filtering `null` or unparseable rows.
pub fn parse_playlist_tracks_positioned(
    val: &JsonValue,
    base_offset: usize,
) -> Vec<PositionedItem<Track>> {
    let arr = match val.get("items").and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, entry) in arr.iter().enumerate() {
        if let Some(track) = parse_playlist_track_item(entry) {
            out.push(PositionedItem {
                position: base_offset + idx,
                item: track,
            });
        }
    }
    out
}

pub fn parse_playlist_summary(val: &JsonValue) -> Option<PlaylistSummary> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id_str = opt_str(val, "id");
    let name_str = opt_str(val, "name");
    // Spotifast null-playlist filtering: Spotify search often returns null or empty playlist shells
    if id_str.is_none() && name_str.is_none() {
        return None;
    }
    let id = id_str.map(String::from).unwrap_or_default();
    let name = name_str.map(String::from).unwrap_or_default();
    let owner_obj = val.get("owner");
    let owner_name = owner_obj
        .and_then(|o| opt_str(o, "display_name"))
        .map(String::from)
        .or_else(|| {
            owner_obj.and_then(|o| opt_str(o, "id")).map(|oid| {
                if oid.eq_ignore_ascii_case("spotify") {
                    "Spotify".to_string()
                } else {
                    oid.to_string()
                }
            })
        })
        .unwrap_or_default();
    // Prefer 2026 `items.total` over classic `tracks.total` (Spotifast pattern)
    let total_tracks = val
        .path(&["items", "total"])
        .and_then(JsonValue::as_u64)
        .or_else(|| val.path(&["tracks", "total"]).and_then(JsonValue::as_u64))
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(0);

    Some(PlaylistSummary {
        id,
        uri: str_field(val, "uri"),
        name,
        description: str_field(val, "description"),
        owner_name,
        total_tracks,
        images: parse_images(val.get("images")),
        collaborative: bool_field(val, "collaborative"),
    })
}

pub fn parse_show_summary(val: &JsonValue) -> Option<ShowSummary> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id = opt_str(val, "id");
    let name = opt_str(val, "name");
    if id.is_none() && name.is_none() {
        return None;
    }
    Some(ShowSummary {
        id: id.map(String::from).unwrap_or_default(),
        uri: str_field(val, "uri"),
        name: name.map(String::from).unwrap_or_default(),
        publisher: str_field(val, "publisher"),
        description: str_field(val, "description"),
        total_episodes: u32_field(val, "total_episodes"),
        images: parse_images(val.get("images")),
    })
}

pub fn parse_episode_summary(val: &JsonValue) -> Option<EpisodeSummary> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id_str = opt_str(val, "id");
    let name_str = opt_str(val, "name");
    let uri_str = opt_str(val, "uri");
    if id_str.is_none() && name_str.is_none() && uri_str.is_none() {
        return None;
    }
    let id = id_str.map(String::from).unwrap_or_default();
    let name = name_str.map(String::from).unwrap_or_default();
    let uri = uri_str.map(String::from).unwrap_or_default();
    let show = val.get("show");
    let show_name = show.map(|s| str_field(s, "name")).unwrap_or_default();
    let mut images = parse_images(val.get("images"));
    if images.is_empty() {
        images = parse_images(show.and_then(|s| s.get("images")));
    }
    let resume_point = val.get("resume_point");
    let resume_position_ms = resume_point
        .map(|rp| u32_field(rp, "resume_position_ms"))
        .unwrap_or(0);
    let fully_played = resume_point
        .map(|rp| bool_field(rp, "fully_played"))
        .unwrap_or(false);

    Some(EpisodeSummary {
        id,
        uri,
        name,
        description: str_field(val, "description"),
        show_name,
        release_date: str_field(val, "release_date"),
        duration_ms: u32_field(val, "duration_ms"),
        resume_position_ms,
        fully_played,
        images,
    })
}

pub fn parse_playback_context(ctx: &JsonValue) -> Option<PlaybackContext> {
    if matches!(ctx, JsonValue::Null) {
        return None;
    }
    let uri = opt_str(ctx, "uri")?.to_string();
    let kind = match ctx.get("type").and_then(JsonValue::as_str) {
        Some("album") => ContentKind::Album,
        Some("playlist") => ContentKind::Playlist,
        Some("artist") => ContentKind::Artist,
        Some("show") => ContentKind::Show,
        Some("episode") => ContentKind::Episode,
        _ => ContentKind::Track,
    };
    Some(PlaybackContext {
        uri,
        kind,
        title: String::new(),
    })
}

pub fn parse_play_history_entry(val: &JsonValue) -> Option<PlayHistoryEntry> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let track = val.get("track").and_then(parse_track)?;
    let played_at = val
        .get("played_at")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let context = val.get("context").and_then(parse_playback_context);
    Some(PlayHistoryEntry {
        track,
        played_at,
        context,
    })
}

/// Parses a JSON array of booleans returned by `/me/*/contains` endpoints.
pub fn parse_bool_array(val: &JsonValue) -> Vec<bool> {
    match val.as_array() {
        Some(arr) => arr
            .iter()
            .map(|v| v.as_bool().unwrap_or(false))
            .collect(),
        None => Vec::new(),
    }
}

pub fn parse_user_profile(val: &JsonValue) -> UserProfile {
    let id = str_field(val, "id");
    let display_name = val
        .get("display_name")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let avatar_url = val
        .get("images")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.iter().find_map(|item| opt_str(item, "url")))
        .map(String::from)
        .unwrap_or_default();
    UserProfile {
        id,
        display_name,
        country: str_field(val, "country"),
        product: str_field(val, "product"),
        avatar_url,
    }
}

pub fn parse_connect_device(val: &JsonValue) -> Option<ConnectDevice> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id_str = opt_str(val, "id");
    let name_str = opt_str(val, "name");
    if id_str.is_none() && name_str.is_none() {
        return None;
    }
    let id = id_str.map(String::from).unwrap_or_default();
    let name = name_str.map(String::from).unwrap_or_default();
    let volume_percent = val
        .get("volume_percent")
        .and_then(JsonValue::as_u64)
        .map(|v| v.min(100) as u8)
        .unwrap_or(0);
    Some(ConnectDevice {
        id,
        name,
        kind: str_field(val, "type"),
        is_active: bool_field(val, "is_active"),
        is_restricted: bool_field(val, "is_restricted"),
        volume_percent,
        is_local_tv: false,
    })
}

pub fn parse_playback_state(val: &JsonValue) -> Option<PlaybackState> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let device = val.get("device").and_then(parse_connect_device);
    let volume_percent = device.as_ref().map(|d| d.volume_percent).unwrap_or(0);
    let track = val.get("item").and_then(parse_track);
    let repeat_str = val
        .get("repeat_state")
        .and_then(JsonValue::as_str)
        .unwrap_or("off");
    let context = val.get("context").and_then(parse_playback_context);

    Some(PlaybackState {
        is_playing: bool_field(val, "is_playing"),
        progress_ms: u32_field(val, "progress_ms"),
        track,
        device,
        shuffle: bool_field(val, "shuffle_state"),
        repeat: RepeatMode::from_spotify_str(repeat_str),
        volume_percent,
        context,
        timestamp_ms: u64_field(val, "timestamp"),
    })
}

/// Parses a paginated search category object (`tracks`, `artists`, `albums`, `playlists`, `shows`, `episodes`).
pub fn parse_search_page<T, F>(val: Option<&JsonValue>, mut f: F) -> SearchPage<T>
where
    F: FnMut(&JsonValue) -> Option<T>,
{
    let obj = match val {
        Some(v) if !matches!(v, JsonValue::Null) => v,
        _ => return SearchPage::default(),
    };
    let total = u32_field(obj, "total");
    let limit = u32_field(obj, "limit");
    let offset = u32_field(obj, "offset");
    let next = obj
        .get("next")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let items = match obj.get("items").and_then(JsonValue::as_array) {
        Some(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                if let Some(parsed) = f(item) {
                    out.push(parsed);
                }
            }
            out
        }
        None => Vec::new(),
    };

    SearchPage {
        items,
        total,
        limit,
        offset,
        next,
    }
}

/// Parses all 6 Spotify search categories (`tracks`, `artists`, `albums`, `playlists`, `shows`, `episodes`)
/// with pagination metadata and null-entry filtering.
pub fn parse_full_search_results(query: &str, val: &JsonValue) -> FullSearchResults {
    let tracks = parse_search_page(val.get("tracks"), parse_track);
    let artists = parse_search_page(val.get("artists"), parse_artist_profile);
    let albums = parse_search_page(val.get("albums"), parse_album_summary);
    // Spotifast null-playlist filtering: Spotify search routinely emits `null` entries
    // inside `playlists.items`. Filter both explicit JSON nulls and empty shells.
    let playlists = parse_search_page(val.get("playlists"), |item| {
        let p = parse_playlist_summary(item)?;
        if p.id.is_empty() {
            None
        } else {
            Some(p)
        }
    });
    let shows = parse_search_page(val.get("shows"), parse_show_summary);
    let episodes = parse_search_page(val.get("episodes"), parse_episode_summary);

    FullSearchResults {
        query: query.to_string(),
        tracks,
        artists,
        albums,
        playlists,
        shows,
        episodes,
    }
}

pub fn parse_search_results(query: &str, val: &JsonValue) -> SearchResults {
    parse_full_search_results(query, val).to_summary()
}

/// Extracts Spotify error message and optional `reason` (e.g. `"QUOTA_EXCEEDED"`).
pub fn parse_api_error(body: &str) -> (Option<String>, Option<String>) {
    let json = match JsonValue::parse(body) {
        Ok(v) => v,
        Err(_) => return (None, None),
    };
    let err_obj = match json.get("error") {
        Some(v) => v,
        None => return (None, None),
    };
    let msg = opt_str(err_obj, "message").map(String::from);
    let reason = opt_str(err_obj, "reason").map(String::from);
    (msg, reason)
}
