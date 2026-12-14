//! Atomic JSON snapshot serialization and deserialization for `SmartQueue`.

use crate::{QueueSource, QueuedTrack, SmartQueue, MAX_CONTEXT_TRACKS, MAX_HISTORY};
use spotirust_core::error::{Error, Result};
use spotirust_core::json::JsonValue;
use spotirust_core::models::{
    AlbumSummary, ArtistSummary, ContentKind, ImageRef, PlaybackContext, RepeatMode, Track,
};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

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

fn content_kind_from_str(s: &str) -> ContentKind {
    match s {
        "album" => ContentKind::Album,
        "playlist" => ContentKind::Playlist,
        "artist" => ContentKind::Artist,
        "show" => ContentKind::Show,
        "episode" => ContentKind::Episode,
        "radio" => ContentKind::Radio,
        "liked_songs" => ContentKind::LikedSongs,
        _ => ContentKind::Track,
    }
}

fn queue_source_to_str(src: QueueSource) -> &'static str {
    match src {
        QueueSource::User => "user",
        QueueSource::Context => "context",
        QueueSource::Autoplay => "autoplay",
    }
}

fn queue_source_from_str(s: &str) -> QueueSource {
    match s {
        "user" => QueueSource::User,
        "autoplay" => QueueSource::Autoplay,
        _ => QueueSource::Context,
    }
}

fn parse_u64_lossless(v: &JsonValue) -> Option<u64> {
    match v {
        JsonValue::String(s) => s.trim().parse::<u64>().ok(),
        JsonValue::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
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

fn image_from_json(v: &JsonValue) -> ImageRef {
    ImageRef {
        url: v
            .get("url")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        width: v.get("width").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        height: v.get("height").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
    }
}

fn artist_to_json(a: &ArtistSummary) -> JsonValue {
    JsonValue::object(vec![
        ("id", JsonValue::String(a.id.clone())),
        ("uri", JsonValue::String(a.uri.clone())),
        ("name", JsonValue::String(a.name.clone())),
    ])
}

fn artist_from_json(v: &JsonValue) -> ArtistSummary {
    ArtistSummary {
        id: v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        uri: v
            .get("uri")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        name: v
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    }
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

fn album_from_json(v: &JsonValue) -> AlbumSummary {
    AlbumSummary {
        id: v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        uri: v
            .get("uri")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        name: v
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        release_date: v
            .get("release_date")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        total_tracks: v.get("total_tracks").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        images: v
            .get("images")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().map(image_from_json).collect())
            .unwrap_or_default(),
        artists: v
            .get("artists")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().map(artist_from_json).collect())
            .unwrap_or_default(),
    }
}

pub(crate) fn track_to_json(t: &Track) -> JsonValue {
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

pub(crate) fn track_from_json(v: &JsonValue) -> Option<Track> {
    let id = v.get("id").and_then(|x| x.as_str())?.to_string();
    Some(Track {
        id,
        uri: v
            .get("uri")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        name: v
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        artists: v
            .get("artists")
            .and_then(|x| x.as_array())
            .map(|arr| arr.iter().map(artist_from_json).collect())
            .unwrap_or_default(),
        album: v
            .get("album")
            .map(album_from_json)
            .unwrap_or_else(AlbumSummary::default),
        duration_ms: v.get("duration_ms").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        explicit: v.get("explicit").and_then(|x| x.as_bool()).unwrap_or(false),
        is_playable: v
            .get("is_playable")
            .and_then(|x| x.as_bool())
            .unwrap_or(true),
        preview_url: v
            .get("preview_url")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        track_number: v.get("track_number").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        liked: v.get("liked").and_then(|x| x.as_bool()).unwrap_or(false),
    })
}

fn queued_track_to_json(q: &QueuedTrack) -> JsonValue {
    JsonValue::object(vec![
        ("uid", JsonValue::String(q.uid.to_string())),
        ("track", track_to_json(&q.track)),
        (
            "source",
            JsonValue::String(queue_source_to_str(q.source).to_string()),
        ),
    ])
}

fn queued_track_from_json(v: &JsonValue) -> Option<QueuedTrack> {
    let uid = v.get("uid").and_then(parse_u64_lossless).unwrap_or(0);
    let track = v.get("track").and_then(track_from_json)?;
    let source = v
        .get("source")
        .and_then(|x| x.as_str())
        .map(queue_source_from_str)
        .unwrap_or(QueueSource::Context);
    Some(QueuedTrack { uid, track, source })
}

fn context_to_json(ctx: &PlaybackContext) -> JsonValue {
    JsonValue::object(vec![
        ("uri", JsonValue::String(ctx.uri.clone())),
        (
            "kind",
            JsonValue::String(content_kind_to_str(ctx.kind).to_string()),
        ),
        ("title", JsonValue::String(ctx.title.clone())),
    ])
}

fn context_from_json(v: &JsonValue) -> Option<PlaybackContext> {
    let uri = v.get("uri").and_then(|x| x.as_str())?.to_string();
    let kind = v
        .get("kind")
        .and_then(|x| x.as_str())
        .map(content_kind_from_str)
        .unwrap_or(ContentKind::Playlist);
    let title = v
        .get("title")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Some(PlaybackContext { uri, kind, title })
}

pub(crate) fn queue_to_json(q: &SmartQueue) -> JsonValue {
    JsonValue::object(vec![
        ("version", JsonValue::Number(1.0)),
        (
            "playing_next",
            JsonValue::Array(q.playing_next.iter().map(queued_track_to_json).collect()),
        ),
        (
            "next_up",
            JsonValue::Array(q.next_up.iter().map(queued_track_to_json).collect()),
        ),
        (
            "history",
            JsonValue::Array(q.history.iter().map(track_to_json).collect()),
        ),
        (
            "context_tracks",
            JsonValue::Array(q.context_tracks.iter().map(track_to_json).collect()),
        ),
        (
            "context_cursor",
            JsonValue::String(q.context_cursor.to_string()),
        ),
        (
            "current",
            match &q.current {
                Some(t) => track_to_json(t),
                None => JsonValue::Null,
            },
        ),
        (
            "context",
            match &q.context {
                Some(c) => context_to_json(c),
                None => JsonValue::Null,
            },
        ),
        (
            "repeat",
            JsonValue::String(q.repeat.as_spotify_str().to_string()),
        ),
        ("shuffle", JsonValue::Bool(q.shuffle)),
        ("autoplay", JsonValue::Bool(q.autoplay)),
        (
            "mutation_seq",
            JsonValue::String(q.mutation_seq.to_string()),
        ),
        (
            "dedup_window_ms",
            JsonValue::String(q.dedup_window_ms.to_string()),
        ),
        ("next_uid", JsonValue::String(q.next_uid.to_string())),
        (
            "shuffle_seed",
            JsonValue::String(q.shuffle_seed.to_string()),
        ),
    ])
}

pub(crate) fn queue_from_json(v: &JsonValue) -> Result<SmartQueue> {
    if v.as_object().is_none() {
        return Err(Error::Decode(
            "Queue snapshot root must be a JSON object".into(),
        ));
    }
    let playing_next: Vec<QueuedTrack> = v
        .get("playing_next")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(queued_track_from_json).collect())
        .unwrap_or_default();
    let mut next_up: Vec<QueuedTrack> = v
        .get("next_up")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(queued_track_from_json).collect())
        .unwrap_or_default();
    if next_up.len() > MAX_CONTEXT_TRACKS {
        next_up.truncate(MAX_CONTEXT_TRACKS);
    }

    let mut history: Vec<Track> = v
        .get("history")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(track_from_json).collect())
        .unwrap_or_default();
    if history.len() > MAX_HISTORY {
        let excess = history.len() - MAX_HISTORY;
        history.drain(0..excess);
    }

    let mut context_tracks: Vec<Track> = v
        .get("context_tracks")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(track_from_json).collect())
        .unwrap_or_default();
    if context_tracks.len() > MAX_CONTEXT_TRACKS {
        context_tracks.truncate(MAX_CONTEXT_TRACKS);
    }

    let context_cursor = v
        .get("context_cursor")
        .and_then(parse_u64_lossless)
        .unwrap_or(0) as usize;
    let current = v.get("current").and_then(track_from_json);
    let context = v.get("context").and_then(context_from_json);
    let repeat = v
        .get("repeat")
        .and_then(|x| x.as_str())
        .map(RepeatMode::from_spotify_str)
        .unwrap_or(RepeatMode::Off);
    let shuffle = v.get("shuffle").and_then(|x| x.as_bool()).unwrap_or(false);
    let autoplay = v.get("autoplay").and_then(|x| x.as_bool()).unwrap_or(true);
    let mutation_seq = v
        .get("mutation_seq")
        .and_then(parse_u64_lossless)
        .unwrap_or(0);
    let dedup_window_ms = v
        .get("dedup_window_ms")
        .and_then(parse_u64_lossless)
        .unwrap_or(crate::DEFAULT_DEDUP_WINDOW_MS);

    let max_existing_uid = playing_next
        .iter()
        .chain(next_up.iter())
        .map(|q| q.uid)
        .max()
        .unwrap_or(0);
    let stored_uid = v.get("next_uid").and_then(parse_u64_lossless).unwrap_or(1);
    let next_uid = stored_uid.max(max_existing_uid.saturating_add(1));

    let shuffle_seed = v
        .get("shuffle_seed")
        .and_then(parse_u64_lossless)
        .unwrap_or(0x9e37_79b9_7f4a_7c15 ^ mutation_seq.wrapping_mul(0xbf58_476d_1ce4_e5b9));

    Ok(SmartQueue {
        playing_next,
        next_up,
        history,
        current,
        context,
        repeat,
        shuffle,
        autoplay,
        mutation_seq,
        dedup_window_ms,
        context_tracks,
        context_cursor,
        next_uid,
        last_add_track_id: None,
        last_add_timestamp_ms: None,
        last_album_add_key: None,
        last_album_add_timestamp_ms: None,
        shuffle_seed,
        optimistic_base: None,
        optimistic_log: Vec::new(),
    })
}

pub(crate) fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp_path = tmp_path_for(path);
    let write_res = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}
