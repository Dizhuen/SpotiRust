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

/// Appends a JSON-escaped string literal (including surrounding quotes) directly to `out`.
fn write_json_str(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_image_json(out: &mut String, img: &ImageRef) {
    use std::fmt::Write;
    out.push_str("{\"url\":");
    write_json_str(out, &img.url);
    let _ = write!(out, ",\"width\":{},\"height\":{}}}", img.width, img.height);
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

fn write_artist_json(out: &mut String, a: &ArtistSummary) {
    out.push_str("{\"id\":");
    write_json_str(out, &a.id);
    out.push_str(",\"uri\":");
    write_json_str(out, &a.uri);
    out.push_str(",\"name\":");
    write_json_str(out, &a.name);
    out.push('}');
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

fn write_album_json(out: &mut String, a: &AlbumSummary) {
    use std::fmt::Write;
    out.push_str("{\"id\":");
    write_json_str(out, &a.id);
    out.push_str(",\"uri\":");
    write_json_str(out, &a.uri);
    out.push_str(",\"name\":");
    write_json_str(out, &a.name);
    out.push_str(",\"release_date\":");
    write_json_str(out, &a.release_date);
    let _ = write!(out, ",\"total_tracks\":{},\"images\":[", a.total_tracks);
    for (i, img) in a.images.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_image_json(out, img);
    }
    out.push_str("],\"artists\":[");
    for (i, art) in a.artists.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_artist_json(out, art);
    }
    out.push_str("]}");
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

fn write_track_json(out: &mut String, t: &Track) {
    use std::fmt::Write;
    out.push_str("{\"id\":");
    write_json_str(out, &t.id);
    out.push_str(",\"uri\":");
    write_json_str(out, &t.uri);
    out.push_str(",\"name\":");
    write_json_str(out, &t.name);
    out.push_str(",\"artists\":[");
    for (i, art) in t.artists.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_artist_json(out, art);
    }
    out.push_str("],\"album\":");
    write_album_json(out, &t.album);
    let _ = write!(
        out,
        ",\"duration_ms\":{},\"explicit\":{},\"is_playable\":{},\"preview_url\":",
        t.duration_ms, t.explicit, t.is_playable
    );
    match &t.preview_url {
        Some(u) => write_json_str(out, u),
        None => out.push_str("null"),
    }
    let _ = write!(
        out,
        ",\"track_number\":{},\"liked\":{}}}",
        t.track_number, t.liked
    );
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

fn write_queued_track_json(out: &mut String, q: &QueuedTrack) {
    use std::fmt::Write;
    let _ = write!(out, "{{\"uid\":\"{}\",\"track\":", q.uid);
    write_track_json(out, &q.track);
    out.push_str(",\"source\":");
    write_json_str(out, queue_source_to_str(q.source));
    out.push('}');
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

fn write_context_json(out: &mut String, ctx: &PlaybackContext) {
    out.push_str("{\"uri\":");
    write_json_str(out, &ctx.uri);
    out.push_str(",\"kind\":");
    write_json_str(out, content_kind_to_str(ctx.kind));
    out.push_str(",\"title\":");
    write_json_str(out, &ctx.title);
    out.push('}');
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

/// Streams the full queue snapshot directly to a pre-sized JSON `String` without
/// allocating an intermediate `JsonValue` DOM tree (eliminates thousands of heap
/// allocations on webOS 3.5 when saving 500-track queues).
pub(crate) fn queue_to_json_string(q: &SmartQueue) -> String {
    use std::fmt::Write;
    let total_tracks =
        q.playing_next.len() + q.next_up.len() + q.history.len() + q.context_tracks.len() + 1;
    let mut out = String::with_capacity(512 + total_tracks * 320);

    out.push_str("{\"version\":1,\"playing_next\":[");
    for (i, item) in q.playing_next.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_queued_track_json(&mut out, item);
    }
    out.push_str("],\"next_up\":[");
    for (i, item) in q.next_up.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_queued_track_json(&mut out, item);
    }
    out.push_str("],\"history\":[");
    for (i, t) in q.history.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_track_json(&mut out, t);
    }
    out.push_str("],\"context_tracks\":[");
    for (i, t) in q.context_tracks.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_track_json(&mut out, t);
    }
    let _ = write!(out, "],\"context_cursor\":\"{}\",\"current\":", q.context_cursor);
    match &q.current {
        Some(t) => write_track_json(&mut out, t),
        None => out.push_str("null"),
    }
    out.push_str(",\"context\":");
    match &q.context {
        Some(c) => write_context_json(&mut out, c),
        None => out.push_str("null"),
    }
    out.push_str(",\"repeat\":");
    write_json_str(&mut out, q.repeat.as_spotify_str());
    let _ = write!(
        out,
        ",\"shuffle\":{},\"autoplay\":{},\"mutation_seq\":\"{}\",\"dedup_window_ms\":\"{}\",\"next_uid\":\"{}\",\"shuffle_seed\":\"{}\"}}",
        q.shuffle, q.autoplay, q.mutation_seq, q.dedup_window_ms, q.next_uid, q.shuffle_seed
    );
    out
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
