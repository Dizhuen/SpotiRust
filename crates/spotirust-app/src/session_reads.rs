//! Zero-quota catalogue metadata reads over the active `librespot` playback session.
//!
//! Modeled on `spotifast/src/session_reads.rs`: reading artists, albums, playlists,
//! and radio tracks via `librespot_metadata` uses Spotify's native client protocol,
//! which consumes **zero** Spotify Web API Development Mode quota and also opens
//! Spotify-owned / third-party playlists that Web API Development Mode restricts.

#![cfg(feature = "native-playback")]

use std::collections::HashSet;

use librespot_core::spotify_id::SpotifyId;
use librespot_core::{Session, SpotifyUri};
use librespot_metadata::artist::Artist as SessionArtist;
use librespot_metadata::image::Images;
use librespot_metadata::{
    Album as SessionAlbum, Metadata as _, Playlist as SessionPlaylist, Track as SessionTrack,
};
use spotirust_core::models::{
    AlbumSummary, ArtistPage, ArtistProfile, ArtistSummary, ImageRef, RadioStation, Track,
};

const IMAGE_HOST: &str = "https://i.scdn.co/image/";
const MAX_SESSION_COLLECTION_TRACKS: usize = 200;
const MAX_CONCURRENT_METADATA_READS: usize = 6;
const MAX_SESSION_ARTIST_ALBUMS: usize = 12;
const MAX_SESSION_ARTIST_SINGLES: usize = 12;
const MAX_SESSION_ARTIST_APPEARS: usize = 6;
const MAX_SESSION_RELATED_ARTISTS: usize = 8;

fn convert_images(imgs: &Images) -> Vec<ImageRef> {
    imgs.iter()
        .map(|img| ImageRef {
            url: format!("{}{}", IMAGE_HOST, img.id),
            width: u32::try_from(img.width).unwrap_or(0),
            height: u32::try_from(img.height).unwrap_or(0),
        })
        .collect()
}

fn convert_artist_summary(a: &SessionArtist) -> ArtistSummary {
    ArtistSummary {
        id: a.id.to_id().unwrap_or_default(),
        uri: a.id.to_uri().unwrap_or_default(),
        name: a.name.clone(),
    }
}

fn convert_album_summary(a: &SessionAlbum) -> AlbumSummary {
    let year = a.date.year();
    let release_date = if year > 0 {
        format!("{:04}", year)
    } else {
        String::new()
    };
    let total_tracks: u32 = a.discs.iter().map(|d| d.tracks.len() as u32).sum();
    AlbumSummary {
        id: a.id.to_id().unwrap_or_default(),
        uri: a.id.to_uri().unwrap_or_default(),
        name: a.name.clone(),
        artists: a.artists.iter().map(convert_artist_summary).collect(),
        images: convert_images(&a.covers),
        release_date,
        total_tracks,
    }
}

fn convert_track(t: &SessionTrack) -> Track {
    Track {
        id: t.id.to_id().unwrap_or_default(),
        uri: t.id.to_uri().unwrap_or_default(),
        name: t.name.clone(),
        artists: t.artists.iter().map(convert_artist_summary).collect(),
        album: convert_album_summary(&t.album),
        duration_ms: u32::try_from(t.duration).unwrap_or(0),
        explicit: t.is_explicit,
        track_number: u32::try_from(t.number).unwrap_or(0),
        is_playable: true,
        liked: false,
        ..Track::default()
    }
}

async fn resolve_tracks(session: &Session, uris: &[SpotifyUri], cap: usize) -> Vec<Track> {
    let count = uris.len().min(cap);
    if count == 0 {
        return Vec::new();
    }
    let mut slots: Vec<Option<Track>> = vec![None; count];
    let mut set: tokio::task::JoinSet<(usize, Option<Track>)> = tokio::task::JoinSet::new();
    let mut next_idx = 0usize;

    while next_idx < count && set.len() < MAX_CONCURRENT_METADATA_READS {
        let idx = next_idx;
        let uri = uris[idx].clone();
        let sess = session.clone();
        set.spawn(async move {
            let tr = SessionTrack::get(&sess, &uri).await.ok().map(|t| convert_track(&t));
            (idx, tr)
        });
        next_idx += 1;
    }

    while let Some(joined) = set.join_next().await {
        if let Ok((idx, tr)) = joined {
            slots[idx] = tr;
        }
        if next_idx < count {
            let idx = next_idx;
            let uri = uris[idx].clone();
            let sess = session.clone();
            set.spawn(async move {
                let tr = SessionTrack::get(&sess, &uri).await.ok().map(|t| convert_track(&t));
                (idx, tr)
            });
            next_idx += 1;
        }
    }

    slots.into_iter().flatten().collect()
}

/// Fetches the authenticated user's Liked Songs (`spotify:user:<username>:collection`)
/// over the active `librespot` session with **0 Web API calls**.
pub async fn fetch_liked_tracks(session: &Session) -> Result<(Vec<Track>, usize), String> {
    let username = session.username();
    if username.is_empty() {
        return Err("empty librespot session username".into());
    }
    let ctx_uri = format!("spotify:user:{}:collection", username);
    let ctx = session
        .spclient()
        .get_context(&ctx_uri)
        .await
        .map_err(|e| format!("session get_context({}): {}", ctx_uri, e))?;

    let mut seen: HashSet<String> = HashSet::new();
    let mut uris: Vec<SpotifyUri> = Vec::new();
    for page in &ctx.pages {
        for tr in &page.tracks {
            let parsed = match tr.uri.as_deref().filter(|u| !u.is_empty()) {
                Some(uri) => SpotifyUri::from_uri(uri).ok(),
                None => tr
                    .gid
                    .as_deref()
                    .and_then(|raw| SpotifyId::from_raw(raw).ok())
                    .map(|id| SpotifyUri::Track { id }),
            };
            if let Some(uri) = parsed {
                if matches!(uri, SpotifyUri::Track { .. }) {
                    let key = uri.to_uri().unwrap_or_default();
                    if !key.is_empty() && seen.insert(key) {
                        uris.push(uri);
                    }
                }
            }
        }
    }

    if uris.is_empty() {
        return Err("liked songs session context returned 0 tracks".into());
    }

    let total = uris.len();
    let mut tracks = resolve_tracks(session, &uris, MAX_SESSION_COLLECTION_TRACKS).await;
    for tr in &mut tracks {
        tr.liked = true;
    }
    if tracks.is_empty() {
        return Err("failed to resolve liked song metadata".into());
    }
    Ok((tracks, total))
}

async fn resolve_albums(
    session: &Session,
    groups: &[librespot_metadata::artist::AlbumGroup],
    cap: usize,
) -> Vec<AlbumSummary> {
    let mut out = Vec::with_capacity(groups.len().min(cap));
    let mut seen: HashSet<String> = HashSet::new();
    for group in groups {
        if out.len() >= cap {
            break;
        }
        let Some(first_uri) = group.0.first() else {
            continue;
        };
        if let Ok(al) = SessionAlbum::get(session, first_uri).await {
            let summary = convert_album_summary(&al);
            let key = summary.name.trim().to_lowercase();
            if key.is_empty() || seen.insert(key) {
                out.push(summary);
            }
        }
    }
    out
}

/// Fetches a complete [`ArtistPage`] (profile, market top tracks, albums, singles,
/// appears_on, related artists) over the `librespot` session with 0 Web API calls.
pub async fn fetch_artist_page(session: &Session, artist_id: &str) -> Result<ArtistPage, String> {
    let id = SpotifyId::from_base62(artist_id).map_err(|e| format!("invalid artist id: {e}"))?;
    let uri = SpotifyUri::Artist { id };
    let artist = SessionArtist::get(session, &uri)
        .await
        .map_err(|e| format!("session artist read failed: {e}"))?;

    let mut images = convert_images(&artist.portraits);
    if images.is_empty() {
        images = convert_images(&artist.portrait_group);
    }
    let profile = ArtistProfile {
        id: artist.id.to_id().unwrap_or_default(),
        uri: artist.id.to_uri().unwrap_or_default(),
        name: artist.name.clone(),
        genres: Vec::new(),
        followers: 0,
        popularity: artist.popularity.clamp(0, 100) as u8,
        images,
    };

    let country = session.country();
    let top_uris: Vec<SpotifyUri> = artist
        .top_tracks
        .iter()
        .find(|t| t.country == country)
        .or_else(|| artist.top_tracks.iter().find(|t| t.country == "ZZ"))
        .or_else(|| artist.top_tracks.iter().next())
        .map(|t| t.tracks.iter().take(10).cloned().collect())
        .unwrap_or_default();
    let top_tracks = resolve_tracks(session, &top_uris, 10).await;

    let albums = resolve_albums(session, &artist.albums, MAX_SESSION_ARTIST_ALBUMS).await;
    let singles = resolve_albums(session, &artist.singles, MAX_SESSION_ARTIST_SINGLES).await;
    let appears_on = resolve_albums(session, &artist.appears_on_albums, MAX_SESSION_ARTIST_APPEARS).await;

    let mut related_artists = Vec::new();
    for rel_uri in artist.related.iter().take(MAX_SESSION_RELATED_ARTISTS) {
        if let Ok(rel) = SessionArtist::get(session, &rel_uri.id).await {
            let mut rel_imgs = convert_images(&rel.portraits);
            if rel_imgs.is_empty() {
                rel_imgs = convert_images(&rel.portrait_group);
            }
            related_artists.push(ArtistProfile {
                id: rel.id.to_id().unwrap_or_default(),
                uri: rel.id.to_uri().unwrap_or_default(),
                name: rel.name.clone(),
                genres: Vec::new(),
                followers: 0,
                popularity: rel.popularity.clamp(0, 100) as u8,
                images: rel_imgs,
            });
        }
    }

    Ok(ArtistPage {
        artist: profile,
        top_tracks,
        albums,
        singles,
        appears_on,
        related_artists,
        is_following: false,
    })
}

/// Fetches album tracks over the `librespot` session with 0 Web API calls.
pub async fn fetch_album_tracks(
    session: &Session,
    album_id: &str,
) -> Result<(Vec<Track>, usize), String> {
    let id = SpotifyId::from_base62(album_id).map_err(|e| format!("invalid album id: {e}"))?;
    let uri = SpotifyUri::Album { id };
    let album = SessionAlbum::get(session, &uri)
        .await
        .map_err(|e| format!("session album read failed: {e}"))?;
    let mut track_uris: Vec<SpotifyUri> = Vec::new();
    for disc in album.discs.iter() {
        for tr_uri in disc.tracks.iter() {
            track_uris.push(tr_uri.clone());
        }
    }
    let total = track_uris.len();
    let tracks = resolve_tracks(session, &track_uris, MAX_SESSION_COLLECTION_TRACKS).await;
    if tracks.is_empty() && total > 0 {
        return Err("session album resolved 0 tracks".into());
    }
    Ok((tracks, total))
}

/// Fetches playlist tracks over the `librespot` session with 0 Web API calls.
/// Works even for Spotify-owned and third-party playlists blocked in Web API Dev Mode.
pub async fn fetch_playlist_tracks(
    session: &Session,
    playlist_id: &str,
) -> Result<(Vec<Track>, usize), String> {
    let id = SpotifyId::from_base62(playlist_id).map_err(|e| format!("invalid playlist id: {e}"))?;
    let uri = SpotifyUri::Playlist { user: None, id };
    let playlist = SessionPlaylist::get(session, &uri)
        .await
        .map_err(|e| format!("session playlist read failed: {e}"))?;
    let total = playlist.tracks().count();
    let track_uris: Vec<SpotifyUri> = playlist
        .tracks()
        .take(MAX_SESSION_COLLECTION_TRACKS)
        .cloned()
        .collect();
    let tracks = resolve_tracks(session, &track_uris, MAX_SESSION_COLLECTION_TRACKS).await;
    if tracks.is_empty() && total > 0 {
        return Err("session playlist resolved 0 tracks".into());
    }
    Ok((tracks, total))
}

/// Builds a 30-track artist or track radio station over the `librespot` session
/// using the seed artist's top tracks and up to 3 related artists' top tracks (0 Web API calls).
pub async fn fetch_radio(session: &Session, seed_uri: &str) -> Result<RadioStation, String> {
    let (artist_id, title_seed, subtitle, image_url, exclude_track_id) =
        if let Some(aid) = seed_uri.strip_prefix("spotify:artist:") {
            (aid.to_string(), String::new(), String::new(), String::new(), None)
        } else if let Some(tid) = seed_uri.strip_prefix("spotify:track:") {
            let id = SpotifyId::from_base62(tid).map_err(|e| format!("invalid track id: {e}"))?;
            let tr = SessionTrack::get(session, &SpotifyUri::Track { id })
                .await
                .map_err(|e| format!("session seed track read failed: {e}"))?;
            let conv = convert_track(&tr);
            let aid = conv
                .artists
                .first()
                .map(|a| a.id.clone())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "seed track has no artist".to_string())?;
            let img = conv.album.best_image_url().unwrap_or("").to_string();
            (
                aid,
                conv.name.clone(),
                conv.artists_display(),
                img,
                Some(conv.id),
            )
        } else {
            return Err(format!("unsupported radio seed uri: {seed_uri}"));
        };

    let aid_parsed =
        SpotifyId::from_base62(&artist_id).map_err(|e| format!("invalid artist id: {e}"))?;
    let artist = SessionArtist::get(session, &SpotifyUri::Artist { id: aid_parsed })
        .await
        .map_err(|e| format!("session seed artist read failed: {e}"))?;

    let mut seen: HashSet<String> = HashSet::new();
    if let Some(ref ex) = exclude_track_id {
        seen.insert(ex.clone());
    }
    let mut combined: Vec<Track> = Vec::new();
    let country = session.country();

    let seed_top: Vec<SpotifyUri> = artist
        .top_tracks
        .iter()
        .find(|t| t.country == country)
        .or_else(|| artist.top_tracks.iter().find(|t| t.country == "ZZ"))
        .or_else(|| artist.top_tracks.iter().next())
        .map(|t| t.tracks.iter().take(10).cloned().collect())
        .unwrap_or_default();
    for tr in resolve_tracks(session, &seed_top, 10).await {
        if !tr.id.is_empty() && seen.insert(tr.id.clone()) {
            combined.push(tr);
        }
    }

    for rel_uri in artist.related.iter().take(3) {
        if combined.len() >= 30 {
            break;
        }
        if let Ok(rel) = SessionArtist::get(session, &rel_uri.id).await {
            let rel_top: Vec<SpotifyUri> = rel
                .top_tracks
                .iter()
                .find(|t| t.country == country)
                .or_else(|| rel.top_tracks.iter().find(|t| t.country == "ZZ"))
                .or_else(|| rel.top_tracks.iter().next())
                .map(|t| t.tracks.iter().take(10).cloned().collect())
                .unwrap_or_default();
            for tr in resolve_tracks(session, &rel_top, 10).await {
                if combined.len() >= 30 {
                    break;
                }
                if !tr.id.is_empty() && seen.insert(tr.id.clone()) {
                    combined.push(tr);
                }
            }
        }
    }

    if combined.is_empty() {
        return Err("session radio resolved 0 tracks".into());
    }

    let final_title = if !title_seed.is_empty() {
        format!("{} Radio", title_seed)
    } else if !artist.name.is_empty() {
        format!("{} Radio", artist.name)
    } else {
        "Radio".to_string()
    };
    let final_subtitle = if !subtitle.is_empty() {
        subtitle
    } else {
        artist.name.clone()
    };
    let final_image = if !image_url.is_empty() {
        image_url
    } else {
        let mut imgs = convert_images(&artist.portraits);
        if imgs.is_empty() {
            imgs = convert_images(&artist.portrait_group);
        }
        imgs.first().map(|i| i.url.clone()).unwrap_or_default()
    };

    Ok(RadioStation {
        seed_uri: seed_uri.to_string(),
        title: final_title,
        subtitle: final_subtitle,
        image_url: final_image,
        tracks: combined,
    })
}
