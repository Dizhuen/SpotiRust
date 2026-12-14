//! Resilient zero-dependency JSON parsers mapping Spotify Web API payloads
//! into `spotirust_core::models` types.
//!
//! Handles missing/null fields gracefully, filters null playlists in search
//! results (Spotifast pattern), and supports both classic `track` and 2026
//! `/playlists/{id}/items` `item` field shapes.

use spotirust_core::json::JsonValue;
use spotirust_core::models::{
    AlbumSummary, ArtistSummary, ConnectDevice, ContentKind, ImageRef, PlaybackContext,
    PlaybackState, PlaylistSummary, RepeatMode, SearchResults, ShowSummary, Track, UserProfile,
};

fn str_field(val: &JsonValue, key: &str) -> String {
    val.get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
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
        let url = str_field(item, "url");
        if url.is_empty() {
            continue;
        }
        out.push(ImageRef {
            url,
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
    let name = str_field(val, "name");
    let id = str_field(val, "id");
    let uri = str_field(val, "uri");
    if name.is_empty() && id.is_empty() {
        return None;
    }
    Some(ArtistSummary { id, uri, name })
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
    let id = str_field(val, "id");
    let name = str_field(val, "name");
    if id.is_empty() && name.is_empty() {
        return None;
    }
    Some(AlbumSummary {
        id,
        uri: str_field(val, "uri"),
        name,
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
    let id = str_field(val, "id");
    let name = str_field(val, "name");
    let uri = str_field(val, "uri");
    if id.is_empty() && name.is_empty() && uri.is_empty() {
        return None;
    }
    let album = val
        .get("album")
        .and_then(parse_album_summary)
        .unwrap_or_default();
    let is_playable = val
        .get("is_playable")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    let preview_url = val
        .get("preview_url")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    Some(Track {
        id,
        uri,
        name,
        artists: parse_artists(val.get("artists")),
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
    let inner = match val.get("track") {
        Some(t) if !matches!(t, JsonValue::Null) => t,
        _ => match val.get("item") {
            Some(it) if !matches!(it, JsonValue::Null) => it,
            _ => return None,
        },
    };
    parse_track(inner)
}

pub fn parse_playlist_summary(val: &JsonValue) -> Option<PlaylistSummary> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    let id = str_field(val, "id");
    let name = str_field(val, "name");
    // Spotifast null-playlist filtering: Spotify search often returns null or empty playlist shells
    if id.is_empty() && name.is_empty() {
        return None;
    }
    let owner_name = val
        .path(&["owner", "display_name"])
        .and_then(JsonValue::as_str)
        .or_else(|| val.path(&["owner", "id"]).and_then(JsonValue::as_str))
        .unwrap_or("")
        .to_string();
    // Support both classic `tracks.total` and 2026 `items.total`
    let total_tracks = val
        .path(&["tracks", "total"])
        .and_then(JsonValue::as_u64)
        .or_else(|| val.path(&["items", "total"]).and_then(JsonValue::as_u64))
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
    let id = str_field(val, "id");
    let name = str_field(val, "name");
    if id.is_empty() && name.is_empty() {
        return None;
    }
    Some(ShowSummary {
        id,
        uri: str_field(val, "uri"),
        name,
        publisher: str_field(val, "publisher"),
        description: str_field(val, "description"),
        total_episodes: u32_field(val, "total_episodes"),
        images: parse_images(val.get("images")),
    })
}

pub fn parse_user_profile(val: &JsonValue) -> UserProfile {
    let id = str_field(val, "id");
    let display_name = val
        .get("display_name")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let avatar_url = parse_images(val.get("images"))
        .into_iter()
        .next()
        .map(|i| i.url)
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
    let id = str_field(val, "id");
    let name = str_field(val, "name");
    if id.is_empty() && name.is_empty() {
        return None;
    }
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
    let context = val.get("context").and_then(|ctx| {
        if matches!(ctx, JsonValue::Null) {
            return None;
        }
        let uri = str_field(ctx, "uri");
        if uri.is_empty() {
            return None;
        }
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
    });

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

pub fn parse_search_results(query: &str, val: &JsonValue) -> SearchResults {
    let mut out = SearchResults {
        query: query.to_string(),
        ..SearchResults::default()
    };

    if let Some(tracks_obj) = val.get("tracks") {
        out.total_tracks = u32_field(tracks_obj, "total");
        if let Some(arr) = tracks_obj.get("items").and_then(JsonValue::as_array) {
            for item in arr {
                if let Some(t) = parse_track(item) {
                    out.tracks.push(t);
                }
            }
        }
    }

    if let Some(arr) = val
        .path(&["artists", "items"])
        .and_then(JsonValue::as_array)
    {
        for item in arr {
            if let Some(a) = parse_artist_summary(item) {
                out.artists.push(a);
            }
        }
    }

    if let Some(arr) = val.path(&["albums", "items"]).and_then(JsonValue::as_array) {
        for item in arr {
            if let Some(a) = parse_album_summary(item) {
                out.albums.push(a);
            }
        }
    }

    // Spotifast null-playlist filtering: Spotify search routinely emits `null` entries
    // inside `playlists.items`. Filter both explicit JSON nulls and empty shells.
    if let Some(arr) = val
        .path(&["playlists", "items"])
        .and_then(JsonValue::as_array)
    {
        for item in arr {
            if let Some(p) = parse_playlist_summary(item) {
                if !p.id.is_empty() {
                    out.playlists.push(p);
                }
            }
        }
    }

    if let Some(arr) = val.path(&["shows", "items"]).and_then(JsonValue::as_array) {
        for item in arr {
            if let Some(s) = parse_show_summary(item) {
                out.shows.push(s);
            }
        }
    }

    out
}

/// Extracts Spotify error message and optional `reason` (e.g. `"QUOTA_EXCEEDED"`).
pub fn parse_api_error(body: &str) -> (Option<String>, Option<String>) {
    let json = match JsonValue::parse(body) {
        Ok(v) => v,
        Err(_) => return (None, None),
    };
    let msg = json
        .path(&["error", "message"])
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let reason = json
        .path(&["error", "reason"])
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    (msg, reason)
}
