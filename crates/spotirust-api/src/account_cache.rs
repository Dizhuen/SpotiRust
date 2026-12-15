//! Persistent account-scoped disk cache for Home, Profile, and Library snapshots.
//!
//! Modeled directly on `spotifast/src/account_cache.rs`:
//! - Every file is wrapped in a versioned envelope (`version = 1`, `account_id`, `data`).
//! - Writes are atomic (`<file>.tmp` -> `write_all` -> `sync_all` -> `rename`, removing any
//!   stale `.tmp` file first) so a power loss or crash on LG webOS 3.5 never corrupts the
//!   previous good snapshot.
//! - Reads verify `version == ACCOUNT_CACHE_VERSION && account_id == expected_account_id`,
//!   cleanly returning `None` for missing, corrupt, oversized, older-format, or cross-account files.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use spotirust_core::json::JsonValue;
use spotirust_core::models::{
    AlbumSummary, ArtistSummary, ContentKind, HomeFeed, HomeShelf, ImageRef, PlaylistSummary,
    ShortcutCard, ShowSummary, Track, UserProfile,
};

pub const ACCOUNT_CACHE_VERSION: u32 = 1;
/// Spotifast-aligned freshness window (15 minutes) for persisted account snapshots.
pub const ACCOUNT_CACHE_FRESH_SECS: u64 = 15 * 60;
const MAX_ACCOUNT_CACHE_BYTES: u64 = 4 * 1024 * 1024;

const HOME_FILE: &str = "home.json";
const PROFILE_FILE: &str = "profile.json";
const PLAYLISTS_FILE: &str = "playlists.json";
const ALBUMS_FILE: &str = "albums.json";
const ARTISTS_FILE: &str = "artists.json";
const SHOWS_FILE: &str = "shows.json";
const LIKED_FILE: &str = "liked.json";
pub const MAX_CACHED_LIKED_TRACKS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCacheEnvelope<T> {
    pub version: u32,
    pub account_id: String,
    pub data: T,
}

impl<T> AccountCacheEnvelope<T> {
    pub fn new(account_id: impl Into<String>, data: T) -> Self {
        Self {
            version: ACCOUNT_CACHE_VERSION,
            account_id: account_id.into(),
            data,
        }
    }
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

fn write_envelope_atomic(path: &Path, account_id: &str, data: JsonValue) -> std::io::Result<()> {
    if account_id.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "account_id must not be empty",
        ));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let envelope = JsonValue::object(vec![
        ("version", JsonValue::Number(ACCOUNT_CACHE_VERSION as f64)),
        ("account_id", JsonValue::String(account_id.to_string())),
        ("data", data),
    ]);
    let serialized = envelope.to_json_string();
    let tmp = tmp_path_for(path);
    let _ = fs::remove_file(&tmp);

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(serialized.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn read_envelope_data(path: &Path, expected_account_id: &str) -> Option<JsonValue> {
    if expected_account_id.is_empty() {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ACCOUNT_CACHE_BYTES {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let root = JsonValue::parse(&raw).ok()?;
    let version = root.get("version").and_then(JsonValue::as_u64)?;
    if version != ACCOUNT_CACHE_VERSION as u64 {
        return None;
    }
    let account_id = root.get("account_id").and_then(JsonValue::as_str)?;
    if account_id != expected_account_id {
        return None;
    }
    root.get("data").cloned()
}

// ============================================================================
// Public Disk Cache Operations
// ============================================================================

pub fn save_home_feed(dir: &Path, account_id: &str, feed: &HomeFeed) -> std::io::Result<()> {
    write_envelope_atomic(&dir.join(HOME_FILE), account_id, home_feed_to_json(feed))
}

pub fn load_home_feed(dir: &Path, account_id: &str) -> Option<HomeFeed> {
    let data = read_envelope_data(&dir.join(HOME_FILE), account_id)?;
    home_feed_from_json(&data)
}

pub fn save_user_profile(
    dir: &Path,
    account_id: &str,
    profile: &UserProfile,
) -> std::io::Result<()> {
    write_envelope_atomic(
        &dir.join(PROFILE_FILE),
        account_id,
        user_profile_to_json(profile),
    )
}

pub fn load_user_profile(dir: &Path, account_id: &str) -> Option<UserProfile> {
    let data = read_envelope_data(&dir.join(PROFILE_FILE), account_id)?;
    user_profile_from_json(&data)
}

pub fn save_playlists(
    dir: &Path,
    account_id: &str,
    playlists: &[PlaylistSummary],
) -> std::io::Result<()> {
    let arr = JsonValue::Array(playlists.iter().map(playlist_to_json).collect());
    write_envelope_atomic(&dir.join(PLAYLISTS_FILE), account_id, arr)
}

pub fn load_playlists(dir: &Path, account_id: &str) -> Option<Vec<PlaylistSummary>> {
    let data = read_envelope_data(&dir.join(PLAYLISTS_FILE), account_id)?;
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(playlist_from_json(item)?);
    }
    Some(out)
}

pub fn save_albums(dir: &Path, account_id: &str, albums: &[AlbumSummary]) -> std::io::Result<()> {
    let arr = JsonValue::Array(albums.iter().map(album_to_json).collect());
    write_envelope_atomic(&dir.join(ALBUMS_FILE), account_id, arr)
}

pub fn load_albums(dir: &Path, account_id: &str) -> Option<Vec<AlbumSummary>> {
    let data = read_envelope_data(&dir.join(ALBUMS_FILE), account_id)?;
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(album_from_json(item)?);
    }
    Some(out)
}

pub fn save_artists(
    dir: &Path,
    account_id: &str,
    artists: &[ArtistSummary],
) -> std::io::Result<()> {
    let arr = JsonValue::Array(artists.iter().map(artist_to_json).collect());
    write_envelope_atomic(&dir.join(ARTISTS_FILE), account_id, arr)
}

pub fn load_artists(dir: &Path, account_id: &str) -> Option<Vec<ArtistSummary>> {
    let data = read_envelope_data(&dir.join(ARTISTS_FILE), account_id)?;
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(artist_from_json(item)?);
    }
    Some(out)
}

pub fn save_shows(dir: &Path, account_id: &str, shows: &[ShowSummary]) -> std::io::Result<()> {
    let arr = JsonValue::Array(shows.iter().map(show_to_json).collect());
    write_envelope_atomic(&dir.join(SHOWS_FILE), account_id, arr)
}

pub fn load_shows(dir: &Path, account_id: &str) -> Option<Vec<ShowSummary>> {
    let data = read_envelope_data(&dir.join(SHOWS_FILE), account_id)?;
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(show_from_json(item)?);
    }
    Some(out)
}

/// Persists up to `MAX_CACHED_LIKED_TRACKS` (200) Liked Songs atomically so the Library
/// Liked Songs tab can warm-start from disk alongside Home/Profile/Playlists/Albums/Artists/Shows.
pub fn save_liked_tracks(dir: &Path, account_id: &str, tracks: &[Track]) -> std::io::Result<()> {
    let capped_len = tracks.len().min(MAX_CACHED_LIKED_TRACKS);
    let mut arr = Vec::with_capacity(capped_len);
    for track in &tracks[..capped_len] {
        arr.push(track_to_json(track));
    }
    write_envelope_atomic(&dir.join(LIKED_FILE), account_id, JsonValue::Array(arr))
}

pub fn load_liked_tracks(dir: &Path, account_id: &str) -> Option<Vec<Track>> {
    let data = read_envelope_data(&dir.join(LIKED_FILE), account_id)?;
    let arr = data.as_array()?;
    let cap = arr.len().min(MAX_CACHED_LIKED_TRACKS);
    let mut out = Vec::with_capacity(cap);
    for item in arr.iter().take(MAX_CACHED_LIKED_TRACKS) {
        out.push(track_from_json(item)?);
    }
    Some(out)
}


fn is_file_fresh(dir: &Path, filename: &str, max_age_secs: u64) -> bool {
    let path = dir.join(filename);
    let Ok(meta) = fs::metadata(&path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    match modified.elapsed() {
        Ok(age) => age.as_secs() < max_age_secs,
        Err(_) => false,
    }
}

pub fn is_home_fresh(dir: &Path, max_age_secs: u64) -> bool {
    is_file_fresh(dir, HOME_FILE, max_age_secs)
}

pub fn is_profile_fresh(dir: &Path, max_age_secs: u64) -> bool {
    is_file_fresh(dir, PROFILE_FILE, max_age_secs)
}

pub fn is_library_fresh(dir: &Path, max_age_secs: u64) -> bool {
    is_file_fresh(dir, PLAYLISTS_FILE, max_age_secs)
        || is_file_fresh(dir, LIKED_FILE, max_age_secs)
        || is_file_fresh(dir, ALBUMS_FILE, max_age_secs)
}

pub fn is_liked_fresh(dir: &Path, max_age_secs: u64) -> bool {
    is_file_fresh(dir, LIKED_FILE, max_age_secs)
}

pub fn clear_account_cache(dir: &Path) {
    for name in &[
        HOME_FILE,
        PROFILE_FILE,
        PLAYLISTS_FILE,
        ALBUMS_FILE,
        ARTISTS_FILE,
        SHOWS_FILE,
        LIKED_FILE,
    ] {
        let p = dir.join(name);
        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(tmp_path_for(&p));
    }
}

// ============================================================================
// Lossless JSON Encoders / Decoders
// ============================================================================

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

fn content_kind_to_str(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::Track => "track",
        ContentKind::Album => "album",
        ContentKind::Playlist => "playlist",
        ContentKind::Artist => "artist",
        ContentKind::Show => "show",
        ContentKind::Episode => "episode",
        ContentKind::Radio => "radio",
        ContentKind::LikedSongs => "liked_songs",
    }
}

fn content_kind_from_str(raw: &str) -> Option<ContentKind> {
    match raw {
        "track" => Some(ContentKind::Track),
        "album" => Some(ContentKind::Album),
        "playlist" => Some(ContentKind::Playlist),
        "artist" => Some(ContentKind::Artist),
        "show" => Some(ContentKind::Show),
        "episode" => Some(ContentKind::Episode),
        "radio" => Some(ContentKind::Radio),
        "liked_songs" => Some(ContentKind::LikedSongs),
        _ => None,
    }
}

fn image_to_json(img: &ImageRef) -> JsonValue {
    JsonValue::object(vec![
        ("url", JsonValue::String(img.url.clone())),
        ("width", JsonValue::Number(img.width as f64)),
        ("height", JsonValue::Number(img.height as f64)),
    ])
}

fn images_from_json(val: Option<&JsonValue>) -> Vec<ImageRef> {
    let arr = match val.and_then(JsonValue::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let url = str_field(item, "url");
        if !url.is_empty() {
            out.push(ImageRef {
                url,
                width: u32_field(item, "width"),
                height: u32_field(item, "height"),
            });
        }
    }
    out
}

fn card_to_json(card: &ShortcutCard) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(card.id.clone())),
        ("uri", JsonValue::String(card.uri.clone())),
        ("title", JsonValue::String(card.title.clone())),
        ("subtitle", JsonValue::String(card.subtitle.clone())),
        (
            "kind",
            JsonValue::String(content_kind_to_str(card.kind).to_string()),
        ),
        ("image_url", JsonValue::String(card.image_url.clone())),
        (
            "accent_rgb",
            JsonValue::Array(vec![
                JsonValue::Number(card.accent_rgb[0] as f64),
                JsonValue::Number(card.accent_rgb[1] as f64),
                JsonValue::Number(card.accent_rgb[2] as f64),
            ]),
        ),
    ])
}

fn card_from_json(val: &JsonValue) -> Option<ShortcutCard> {
    let kind_raw = val.get("kind").and_then(JsonValue::as_str)?;
    let kind = content_kind_from_str(kind_raw)?;
    let accent_rgb = match val.get("accent_rgb").and_then(JsonValue::as_array) {
        Some(arr) if arr.len() >= 3 => [
            arr[0].as_u64().unwrap_or(0).min(255) as u8,
            arr[1].as_u64().unwrap_or(0).min(255) as u8,
            arr[2].as_u64().unwrap_or(0).min(255) as u8,
        ],
        _ => [0, 0, 0],
    };
    Some(ShortcutCard {
        id: str_field(val, "id"),
        uri: str_field(val, "uri"),
        title: str_field(val, "title"),
        subtitle: str_field(val, "subtitle"),
        kind,
        image_url: str_field(val, "image_url"),
        accent_rgb,
    })
}

fn shelf_to_json(shelf: &HomeShelf) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(shelf.id.clone())),
        ("title", JsonValue::String(shelf.title.clone())),
        (
            "items",
            JsonValue::Array(shelf.items.iter().map(card_to_json).collect()),
        ),
    ])
}

fn shelf_from_json(val: &JsonValue) -> Option<HomeShelf> {
    let items_arr = val.get("items").and_then(JsonValue::as_array)?;
    let mut items = Vec::with_capacity(items_arr.len());
    for item in items_arr {
        items.push(card_from_json(item)?);
    }
    Some(HomeShelf {
        id: str_field(val, "id"),
        title: str_field(val, "title"),
        items,
    })
}

fn home_feed_to_json(feed: &HomeFeed) -> JsonValue {
    JsonValue::object(vec![
        (
            "hero",
            match &feed.hero {
                Some(h) => card_to_json(h),
                None => JsonValue::Null,
            },
        ),
        (
            "shortcuts",
            JsonValue::Array(feed.shortcuts.iter().map(card_to_json).collect()),
        ),
        (
            "shelves",
            JsonValue::Array(feed.shelves.iter().map(shelf_to_json).collect()),
        ),
        (
            "fetched_epoch_secs",
            JsonValue::Number(feed.fetched_epoch_secs as f64),
        ),
    ])
}

fn home_feed_from_json(val: &JsonValue) -> Option<HomeFeed> {
    if val.as_object().is_none() {
        return None;
    }
    let hero = match val.get("hero") {
        None | Some(JsonValue::Null) => None,
        Some(v) => Some(card_from_json(v)?),
    };
    let shortcuts_arr = val.get("shortcuts").and_then(JsonValue::as_array)?;
    let mut shortcuts = Vec::with_capacity(shortcuts_arr.len());
    for item in shortcuts_arr {
        shortcuts.push(card_from_json(item)?);
    }
    let shelves_arr = val.get("shelves").and_then(JsonValue::as_array)?;
    let mut shelves = Vec::with_capacity(shelves_arr.len());
    for item in shelves_arr {
        shelves.push(shelf_from_json(item)?);
    }
    let fetched_epoch_secs = val
        .get("fetched_epoch_secs")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    Some(HomeFeed {
        hero,
        shortcuts,
        shelves,
        fetched_epoch_secs,
    })
}

fn user_profile_to_json(p: &UserProfile) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(p.id.clone())),
        ("display_name", JsonValue::String(p.display_name.clone())),
        ("country", JsonValue::String(p.country.clone())),
        ("product", JsonValue::String(p.product.clone())),
        ("avatar_url", JsonValue::String(p.avatar_url.clone())),
    ])
}

fn user_profile_from_json(val: &JsonValue) -> Option<UserProfile> {
    if val.as_object().is_none() {
        return None;
    }
    let id = str_field(val, "id");
    if id.is_empty() {
        return None;
    }
    Some(UserProfile {
        id,
        display_name: str_field(val, "display_name"),
        country: str_field(val, "country"),
        product: str_field(val, "product"),
        avatar_url: str_field(val, "avatar_url"),
    })
}

fn artist_to_json(a: &ArtistSummary) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(a.id.clone())),
        ("uri", JsonValue::String(a.uri.clone())),
        ("name", JsonValue::String(a.name.clone())),
    ])
}

fn artist_from_json(val: &JsonValue) -> Option<ArtistSummary> {
    if val.as_object().is_none() {
        return None;
    }
    Some(ArtistSummary {
        id: str_field(val, "id"),
        uri: str_field(val, "uri"),
        name: str_field(val, "name"),
    })
}

fn playlist_to_json(p: &PlaylistSummary) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(p.id.clone())),
        ("uri", JsonValue::String(p.uri.clone())),
        ("name", JsonValue::String(p.name.clone())),
        ("description", JsonValue::String(p.description.clone())),
        ("owner_name", JsonValue::String(p.owner_name.clone())),
        ("total_tracks", JsonValue::Number(p.total_tracks as f64)),
        (
            "images",
            JsonValue::Array(p.images.iter().map(image_to_json).collect()),
        ),
        ("collaborative", JsonValue::Bool(p.collaborative)),
    ])
}

fn playlist_from_json(val: &JsonValue) -> Option<PlaylistSummary> {
    if val.as_object().is_none() {
        return None;
    }
    Some(PlaylistSummary {
        id: str_field(val, "id"),
        uri: str_field(val, "uri"),
        name: str_field(val, "name"),
        description: str_field(val, "description"),
        owner_name: str_field(val, "owner_name"),
        total_tracks: u32_field(val, "total_tracks"),
        images: images_from_json(val.get("images")),
        collaborative: val
            .get("collaborative")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
    })
}

fn album_to_json(a: &AlbumSummary) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(a.id.clone())),
        ("uri", JsonValue::String(a.uri.clone())),
        ("name", JsonValue::String(a.name.clone())),
        ("release_date", JsonValue::String(a.release_date.clone())),
        ("total_tracks", JsonValue::Number(a.total_tracks as f64)),
        (
            "images",
            JsonValue::Array(a.images.iter().map(image_to_json).collect()),
        ),
        (
            "artists",
            JsonValue::Array(a.artists.iter().map(artist_to_json).collect()),
        ),
    ])
}

fn album_from_json(val: &JsonValue) -> Option<AlbumSummary> {
    if val.as_object().is_none() {
        return None;
    }
    let artists = match val.get("artists").and_then(JsonValue::as_array) {
        Some(arr) => arr.iter().filter_map(artist_from_json).collect(),
        None => Vec::new(),
    };
    Some(AlbumSummary {
        id: str_field(val, "id"),
        uri: str_field(val, "uri"),
        name: str_field(val, "name"),
        release_date: str_field(val, "release_date"),
        total_tracks: u32_field(val, "total_tracks"),
        images: images_from_json(val.get("images")),
        artists,
    })
}

fn show_to_json(s: &ShowSummary) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(s.id.clone())),
        ("uri", JsonValue::String(s.uri.clone())),
        ("name", JsonValue::String(s.name.clone())),
        ("publisher", JsonValue::String(s.publisher.clone())),
        ("description", JsonValue::String(s.description.clone())),
        ("total_episodes", JsonValue::Number(s.total_episodes as f64)),
        (
            "images",
            JsonValue::Array(s.images.iter().map(image_to_json).collect()),
        ),
    ])
}

fn show_from_json(val: &JsonValue) -> Option<ShowSummary> {
    if val.as_object().is_none() {
        return None;
    }
    Some(ShowSummary {
        id: str_field(val, "id"),
        uri: str_field(val, "uri"),
        name: str_field(val, "name"),
        publisher: str_field(val, "publisher"),
        description: str_field(val, "description"),
        total_episodes: u32_field(val, "total_episodes"),
        images: images_from_json(val.get("images")),
    })
}

fn track_to_json(t: &Track) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(t.id.clone())),
        ("uri", JsonValue::String(t.uri.clone())),
        ("name", JsonValue::String(t.name.clone())),
        (
            "artists",
            JsonValue::Array(t.artists.iter().map(artist_to_json).collect()),
        ),
        ("album", album_to_json(&t.album)),
        ("duration_ms", JsonValue::Number(t.duration_ms as f64)),
        ("explicit", JsonValue::Bool(t.explicit)),
        ("is_playable", JsonValue::Bool(t.is_playable)),
        (
            "preview_url",
            match &t.preview_url {
                Some(u) => JsonValue::String(u.clone()),
                None => JsonValue::Null,
            },
        ),
        ("track_number", JsonValue::Number(t.track_number as f64)),
        ("liked", JsonValue::Bool(t.liked)),
    ])
}

fn track_from_json(val: &JsonValue) -> Option<Track> {
    if val.as_object().is_none() {
        return None;
    }
    let artists = match val.get("artists").and_then(JsonValue::as_array) {
        Some(arr) => arr.iter().filter_map(artist_from_json).collect(),
        None => Vec::new(),
    };
    let album = val
        .get("album")
        .and_then(album_from_json)
        .unwrap_or_default();
    let preview_url = match val.get("preview_url") {
        Some(JsonValue::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    Some(Track {
        id: str_field(val, "id"),
        uri: str_field(val, "uri"),
        name: str_field(val, "name"),
        artists,
        album,
        duration_ms: u32_field(val, "duration_ms"),
        explicit: val
            .get("explicit")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        is_playable: val
            .get("is_playable")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true),
        preview_url,
        track_number: u32_field(val, "track_number"),
        liked: val
            .get("liked")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
    })
}
