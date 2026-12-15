//! Spotify Jam collaborative session manager and pure-`std` LAN invite responder for LG webOS TV.

use crate::zeroconf::{poll_listener_readable, read_http_request, url_decode, HttpReadError};
use spotirust_core::crypto::random_bytes;
use spotirust_core::error::{Error, Result};
use spotirust_core::json::JsonValue;
use spotirust_core::models::{JamGuest, JamSession, Track};
use spotirust_core::qr::QrCode;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const MAX_JAM_GUESTS: usize = 32;
pub const MAX_JAM_QUEUE: usize = 100;
const MAX_CONCURRENT_JAM_WORKERS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JamQueueEntry {
    pub track: Track,
    pub added_by: String,
}

#[derive(Debug, Default)]
pub struct JamManager {
    session: Option<JamSession>,
    queue: Vec<JamQueueEntry>,
    next_guest_seq: u64,
}

impl JamManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new Spotify Jam session on the TV with a unique session ID and shareable join URL.
    pub fn start_jam(&mut self, host_name: &str) -> JamSession {
        let host = if host_name.trim().is_empty() {
            "TV Host".to_string()
        } else {
            host_name.trim().to_string()
        };
        let session_id = generate_jam_id();
        let join_url = format!("https://spotify.com/jam/{}", session_id);
        let host_guest = JamGuest {
            id: "host".to_string(),
            display_name: host.clone(),
            is_host: true,
        };
        let session = JamSession {
            session_id,
            host_name: host,
            join_url,
            guests: vec![host_guest],
            allow_guest_volume: false,
            active: true,
        };
        self.queue.clear();
        self.next_guest_seq = 1;
        self.session = Some(session.clone());
        session
    }

    /// Updates the active Jam session with an official Spotify Web/GraphQL session ID and join URL.
    pub fn set_official_join_url(&mut self, session_id: &str, join_url: &str) -> Result<()> {
        let session = match self.session.as_mut() {
            Some(s) if s.active => s,
            _ => return Err(Error::InvalidInput("No active Jam session".into())),
        };
        if session_id.trim().is_empty() || join_url.trim().is_empty() {
            return Err(Error::InvalidInput("Official Jam session_id and join_url cannot be empty".into()));
        }
        session.session_id = session_id.trim().to_string();
        session.join_url = join_url.trim().to_string();
        Ok(())
    }

    /// Adds a guest participant to the active Jam session (capped at `MAX_JAM_GUESTS = 32`).
    pub fn join_guest(&mut self, display_name: &str) -> Result<JamGuest> {
        let session = match self.session.as_mut() {
            Some(s) if s.active => s,
            _ => return Err(Error::InvalidInput("No active Jam session".into())),
        };
        if session.guests.len() >= MAX_JAM_GUESTS {
            return Err(Error::InvalidInput(format!(
                "Jam session guest limit reached ({})",
                MAX_JAM_GUESTS
            )));
        }
        let clean = display_name.trim();
        if clean.is_empty() {
            return Err(Error::InvalidInput("Guest display name cannot be empty".into()));
        }
        let guest_id = format!("guest-{}", self.next_guest_seq);
        self.next_guest_seq += 1;
        let guest = JamGuest {
            id: guest_id,
            display_name: clean.to_string(),
            is_host: false,
        };
        session.guests.push(guest.clone());
        Ok(guest)
    }

    pub fn remove_guest(&mut self, guest_id: &str) -> bool {
        let session = match self.session.as_mut() {
            Some(s) if s.active => s,
            _ => return false,
        };
        let before = session.guests.len();
        session.guests.retain(|g| g.is_host || g.id != guest_id);
        session.guests.len() != before
    }

    pub fn toggle_guest_volume(&mut self) -> bool {
        if let Some(ref mut session) = self.session {
            if session.active {
                session.allow_guest_volume = !session.allow_guest_volume;
                return session.allow_guest_volume;
            }
        }
        false
    }

    pub fn end_jam(&mut self) {
        if let Some(ref mut session) = self.session {
            session.active = false;
        }
        self.session = None;
        self.queue.clear();
    }

    pub fn session(&self) -> Option<&JamSession> {
        self.session.as_ref().filter(|s| s.active)
    }

    pub fn is_active(&self) -> bool {
        self.session().is_some()
    }

    /// Appends a track to the collaborative Jam queue (capped at `MAX_JAM_QUEUE = 100`).
    pub fn add_to_queue(&mut self, track: Track, added_by: &str) -> Result<()> {
        if !self.is_active() {
            return Err(Error::InvalidInput("No active Jam session".into()));
        }
        if self.queue.len() >= MAX_JAM_QUEUE {
            return Err(Error::InvalidInput(format!(
                "Jam queue limit reached ({})",
                MAX_JAM_QUEUE
            )));
        }
        let contributor = if added_by.trim().is_empty() {
            "Guest".to_string()
        } else {
            added_by.trim().to_string()
        };
        self.queue.push(JamQueueEntry {
            track,
            added_by: contributor,
        });
        Ok(())
    }

    pub fn pop_next_track(&mut self) -> Option<JamQueueEntry> {
        if self.queue.is_empty() {
            None
        } else {
            Some(self.queue.remove(0))
        }
    }

    pub fn queue(&self) -> &[JamQueueEntry] {
        &self.queue
    }

    pub fn join_qr(&self) -> Result<QrCode> {
        let session = match self.session() {
            Some(s) => s,
            None => return Err(Error::InvalidInput("No active Jam session".into())),
        };
        QrCode::encode(&session.join_url)
    }

    pub fn lan_invite_url(&self, host_ip: Ipv4Addr, port: u16) -> Option<String> {
        let session = self.session()?;
        Some(format!("http://{}:{}/jam/{}", host_ip, port, session.session_id))
    }

    pub fn to_invite_json(&self) -> JsonValue {
        match self.session() {
            Some(s) => {
                let guests: Vec<JsonValue> = s
                    .guests
                    .iter()
                    .map(|g| {
                        JsonValue::object(vec![
                            ("id", JsonValue::String(g.id.clone())),
                            ("displayName", JsonValue::String(g.display_name.clone())),
                            ("isHost", JsonValue::Bool(g.is_host)),
                        ])
                    })
                    .collect();
                let queue: Vec<JsonValue> = self
                    .queue
                    .iter()
                    .map(|q| {
                        JsonValue::object(vec![
                            ("trackId", JsonValue::String(q.track.id.clone())),
                            ("trackName", JsonValue::String(q.track.name.clone())),
                            ("addedBy", JsonValue::String(q.added_by.clone())),
                        ])
                    })
                    .collect();
                JsonValue::object(vec![
                    ("active", JsonValue::Bool(true)),
                    ("sessionId", JsonValue::String(s.session_id.clone())),
                    ("hostName", JsonValue::String(s.host_name.clone())),
                    ("joinUrl", JsonValue::String(s.join_url.clone())),
                    ("allowGuestVolume", JsonValue::Bool(s.allow_guest_volume)),
                    ("guests", JsonValue::Array(guests)),
                    ("queue", JsonValue::Array(queue)),
                ])
            }
            None => JsonValue::object(vec![("active", JsonValue::Bool(false))]),
        }
    }
}

fn generate_jam_id() -> String {
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let rnd = random_bytes(12);
    let mut id = String::with_capacity(12);
    for b in rnd {
        id.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
    }
    id
}

// ============================================================================
// Pure-std LAN Jam Invite HTTP Responder
// ============================================================================

pub struct JamInviteResponder {
    addr: SocketAddr,
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl JamInviteResponder {
    pub fn start(
        manager: Arc<Mutex<JamManager>>,
        bind_ip: Ipv4Addr,
        port: u16,
    ) -> Result<Self> {
        let listener = TcpListener::bind((bind_ip, port))?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_flag);
        struct JamWorkerGuard(Arc<AtomicUsize>);
        impl Drop for JamWorkerGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let worker = thread::spawn(move || {
            let active_workers = Arc::new(AtomicUsize::new(0));
            while !worker_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        if active_workers.load(Ordering::SeqCst) >= MAX_CONCURRENT_JAM_WORKERS {
                            send_jam_response(
                                &mut stream,
                                503,
                                "Service Unavailable",
                                r#"{"error":"Jam server busy"}"#,
                            );
                            continue;
                        }
                        active_workers.fetch_add(1, Ordering::SeqCst);
                        let wg = Arc::clone(&active_workers);
                        let mgr_ref = Arc::clone(&manager);
                        thread::spawn(move || {
                            let _guard = JamWorkerGuard(wg);
                            handle_jam_http(&mut stream, &mgr_ref);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let _ = poll_listener_readable(&listener, 50);
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        });

        Ok(Self {
            addr,
            stop_flag,
            worker: Some(worker),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for JamInviteResponder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_jam_http(stream: &mut TcpStream, manager: &Arc<Mutex<JamManager>>) {
    let req = match read_http_request(stream) {
        Ok(r) => r,
        Err(HttpReadError::TooLarge) => {
            send_jam_response(
                stream,
                413,
                "Payload Too Large",
                r#"{"error":"Payload too large"}"#,
            );
            return;
        }
        Err(HttpReadError::Timeout) => {
            send_jam_response(stream, 408, "Request Timeout", r#"{"error":"Timeout"}"#);
            return;
        }
        Err(HttpReadError::Io) => return,
    };

    let (status, status_text, body) = {
        let mut mgr = match manager.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let route = mgr.session().and_then(|s| {
            let rest = req.path.strip_prefix("/jam/")?;
            if rest == s.session_id && req.method == "GET" {
                Some(0u8)
            } else if rest.strip_suffix("/join") == Some(s.session_id.as_str())
                && req.method == "POST"
            {
                Some(1u8)
            } else {
                None
            }
        });
        match route {
            Some(0) => {
                (200, "OK", mgr.to_invite_json().to_json_string())
            }
            Some(1) => {
                let name = extract_name_param(&req.query)
                    .or_else(|| extract_name_param(&req.body))
                    .unwrap_or_default();
                match mgr.join_guest(&name) {
                    Ok(guest) => {
                        let json = JsonValue::object(vec![
                            ("joined", JsonValue::Bool(true)),
                            ("guestId", JsonValue::String(guest.id)),
                            ("displayName", JsonValue::String(guest.display_name)),
                        ]);
                        (200, "OK", json.to_json_string())
                    }
                    Err(e) => {
                        let json = JsonValue::object(vec![
                            ("joined", JsonValue::Bool(false)),
                            ("error", JsonValue::String(e.to_string())),
                        ]);
                        (400, "Bad Request", json.to_json_string())
                    }
                }
            }
            _ => (
                404,
                "Not Found",
                JsonValue::object(vec![("error", JsonValue::String("Jam session not found".into()))])
                    .to_json_string(),
            ),
        }
    };

    send_jam_response(stream, status, status_text, &body);
}

fn send_jam_response(stream: &mut TcpStream, status: u16, status_text: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        status_text,
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn extract_name_param(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        if let Ok(json) = JsonValue::parse(trimmed) {
            if let Some(name) = json
                .get("name")
                .or_else(|| json.get("displayName"))
                .and_then(JsonValue::as_str)
            {
                if !name.trim().is_empty() {
                    return Some(name.trim().to_string());
                }
            }
        }
        return None;
    }
    for pair in raw.split('&') {
        if let Some(eq) = pair.find('=') {
            if &pair[..eq] == "name" {
                let decoded = url_decode(&pair[eq + 1..]);
                if !decoded.trim().is_empty() {
                    return Some(decoded);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn sample_track(id: &str, name: &str) -> Track {
        Track {
            id: id.into(),
            uri: format!("spotify:track:{}", id),
            name: name.into(),
            duration_ms: 210_000,
            is_playable: true,
            ..Track::default()
        }
    }

    #[test]
    fn test_jam_lifecycle_caps_official_url_and_qr() {
        let mut mgr = JamManager::new();
        assert!(!mgr.is_active());
        assert!(mgr.join_qr().is_err());

        let session = mgr.start_jam("Living Room TV");
        assert!(session.active);
        assert!(session.join_url.starts_with("https://spotify.com/jam/"));

        mgr.set_official_join_url("official-xyz", "https://spotify.com/jam/official-xyz")
            .unwrap();
        assert_eq!(mgr.session().unwrap().session_id, "official-xyz");
        assert_eq!(
            mgr.session().unwrap().join_url,
            "https://spotify.com/jam/official-xyz"
        );

        let qr = mgr.join_qr().expect("generate Jam QR code");
        assert!(qr.size >= 21);

        // Guest cap (host + 31 guests = 32)
        for i in 1..MAX_JAM_GUESTS {
            mgr.join_guest(&format!("Guest {}", i)).unwrap();
        }
        assert!(mgr.join_guest("Overflow Guest").is_err());

        // Queue cap (100)
        for i in 0..MAX_JAM_QUEUE {
            mgr.add_to_queue(sample_track(&format!("t{}", i), "Song"), "Guest 1")
                .unwrap();
        }
        assert!(mgr
            .add_to_queue(sample_track("overflow", "Too Many"), "Guest 1")
            .is_err());

        mgr.end_jam();
        assert!(!mgr.is_active());
    }

    #[test]
    fn test_jam_lan_invite_responder_full_body_read() {
        let mgr = Arc::new(Mutex::new(JamManager::new()));
        let sid = {
            let mut g = mgr.lock().unwrap();
            g.start_jam("LG OLED").session_id
        };
        let mut responder =
            JamInviteResponder::start(Arc::clone(&mgr), Ipv4Addr::LOCALHOST, 0).unwrap();
        let addr = responder.local_addr();

        // POST with form body instead of query param
        let form = "name=Dana+WebOS";
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(
            stream,
            "POST /jam/{}/join HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sid,
            addr,
            form.len(),
            form
        )
        .unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        let body = resp.split("\r\n\r\n").nth(1).unwrap_or("");
        let parsed = JsonValue::parse(body).unwrap();
        assert_eq!(parsed.get("joined").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(
            parsed.get("displayName").and_then(JsonValue::as_str),
            Some("Dana WebOS")
        );

        // POST with JSON body {"name": "..."}
        let json_body = r#"{"name":"Alex TV Guest"}"#;
        let mut stream2 = TcpStream::connect(addr).unwrap();
        write!(
            stream2,
            "POST /jam/{}/join HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sid,
            addr,
            json_body.len(),
            json_body
        )
        .unwrap();
        let mut resp2 = String::new();
        stream2.read_to_string(&mut resp2).unwrap();
        let body2 = resp2.split("\r\n\r\n").nth(1).unwrap_or("");
        let parsed2 = JsonValue::parse(body2).unwrap();
        assert_eq!(parsed2.get("joined").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(
            parsed2.get("displayName").and_then(JsonValue::as_str),
            Some("Alex TV Guest")
        );

        responder.stop();
    }
}
