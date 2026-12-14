//! Lightweight LG webOS DevMode session renewal helper.
//!
//! Ported from RustTube's proven DevMode pattern:
//! - Accepts either a full LG `ResetDevModeSession.dev?sessionToken=...` URL
//!   or a raw 32–128 character hexadecimal `sessionToken`.
//! - Pings the locally stored `devmode_url` on startup and on a periodic timer
//!   (default 12 hours).
//! - Never commits or logs session tokens (`Debug` redacts the URL).

use spotirust_core::error::{Error, Result};
use spotirust_core::http::{HttpRequest, HttpTransport};
use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default periodic renewal interval (12 hours), matching RustTube.
pub const DEFAULT_RENEW_INTERVAL_SECS: u64 = 12 * 3600;

const DEVMODE_ENDPOINT: &str = concat!(
    "developer.lge.com",
    "/secure/ResetDevModeSession.dev"
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevModeRenewStatus {
    Renewed,
    HttpError(u16),
}

/// Detects the TV's local LAN IPv4 address for the optional pairing page.
pub fn detect_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

/// Decodes `application/x-www-form-urlencoded` strings.
pub fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let h1 = (bytes[i + 1] as char).to_digit(16);
                let h2 = (bytes[i + 2] as char).to_digit(16);
                if let (Some(a), Some(b)) = (h1, h2) {
                    out.push(((a << 4) | b) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalizes either a full LG DevMode renewal URL or a raw hex `sessionToken`
/// into a canonical `ResetDevModeSession.dev?sessionToken=...` URL.
pub fn normalize_devmode_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with(concat!("https", "://")) || s.starts_with(concat!("http", "://")) {
        if let Some(pos) = s.find("sessionToken=") {
            let after = &s[pos + "sessionToken=".len()..];
            let token_part = after.split('&').next().unwrap_or("");
            if !token_part.is_empty() && s.contains(DEVMODE_ENDPOINT) {
                return Some(s.to_string());
            }
        }
        return None;
    }
    if s.len() >= 32 && s.len() <= 128 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(format!(
            concat!(
                "https",
                "://",
                "developer.lge.com",
                "/secure/ResetDevModeSession.dev?sessionToken={}"
            ),
            s
        ));
    }
    None
}

/// Redacts the `sessionToken` query parameter so it is never written to logs.
pub fn redact_devmode_url(url: &str) -> String {
    if let Some(pos) = url.find("sessionToken=") {
        let prefix = &url[..pos + "sessionToken=".len()];
        let after = &url[pos + "sessionToken=".len()..];
        let suffix = match after.find('&') {
            Some(amp) => &after[amp..],
            None => "",
        };
        format!("{}<REDACTED>{}", prefix, suffix)
    } else if url.is_empty() {
        String::new()
    } else {
        "<REDACTED>".to_string()
    }
}

/// Executes a single LG DevMode session renewal ping without logging the token.
pub fn renew_session(http: &dyn HttpTransport, devmode_url: &str) -> Result<DevModeRenewStatus> {
    let clean = normalize_devmode_url(devmode_url)
        .ok_or_else(|| Error::InvalidInput("Invalid LG DevMode renewal URL".into()))?;
    let mut req = HttpRequest::get(clean);
    req.timeout_ms = 10_000;
    let resp = http.execute(&req)?;
    if resp.status == 200 {
        Ok(DevModeRenewStatus::Renewed)
    } else {
        Ok(DevModeRenewStatus::HttpError(resp.status))
    }
}

/// Periodic LG DevMode session renewer (startup + timer).
pub struct DevModeRenewer {
    devmode_url: Option<String>,
    interval: Duration,
    last_attempt: Option<Instant>,
}

impl fmt::Debug for DevModeRenewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = self
            .devmode_url
            .as_deref()
            .map(redact_devmode_url);
        f.debug_struct("DevModeRenewer")
            .field("devmode_url", &redacted)
            .field("interval", &self.interval)
            .field("has_attempted", &self.last_attempt.is_some())
            .finish()
    }
}

impl DevModeRenewer {
    pub fn new(raw_url: &str) -> Self {
        Self::with_interval(raw_url, Duration::from_secs(DEFAULT_RENEW_INTERVAL_SECS))
    }

    pub fn with_interval(raw_url: &str, interval: Duration) -> Self {
        Self {
            devmode_url: normalize_devmode_url(raw_url),
            interval,
            last_attempt: None,
        }
    }

    pub fn is_configured(&self) -> bool {
        self.devmode_url.is_some()
    }

    pub fn set_url(&mut self, raw_url: &str) -> bool {
        self.devmode_url = normalize_devmode_url(raw_url);
        self.last_attempt = None;
        self.devmode_url.is_some()
    }

    pub fn should_renew(&self) -> bool {
        if self.devmode_url.is_none() {
            return false;
        }
        match self.last_attempt {
            None => true,
            Some(prev) => prev.elapsed() >= self.interval,
        }
    }

    pub fn renew_now(&mut self, http: &dyn HttpTransport) -> Result<DevModeRenewStatus> {
        let url = match self.devmode_url.as_deref() {
            Some(u) => u,
            None => return Err(Error::InvalidInput("LG DevMode URL not configured".into())),
        };
        self.last_attempt = Some(Instant::now());
        renew_session(http, url)
    }

    pub fn tick(&mut self, http: &dyn HttpTransport) -> Option<Result<DevModeRenewStatus>> {
        if self.should_renew() {
            Some(self.renew_now(http))
        } else {
            None
        }
    }
}

/// Optional LAN HTTP pairing server allowing the user to paste the LG DevMode
/// renewal URL from a phone browser without typing a 64-char hex token on TV.
pub struct LocalPairingServer {
    pub local_url: String,
    stop_flag: Arc<AtomicBool>,
}

impl LocalPairingServer {
    pub fn start<F>(on_url: F) -> std::io::Result<Self>
    where
        F: Fn(String) + Send + 'static,
    {
        let listener = TcpListener::bind("0.0.0.0:8765")
            .or_else(|_| TcpListener::bind("0.0.0.0:0"))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let local_url = format!("http://{}:{}/", detect_lan_ip(), port);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let flag_bg = stop_flag.clone();

        std::thread::spawn(move || {
            while !flag_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        handle_client(&mut stream, &on_url);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });

        Ok(Self {
            local_url,
            stop_flag,
        })
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
    }
}

impl Drop for LocalPairingServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_client<F>(stream: &mut TcpStream, on_url: &F)
where
    F: Fn(String) + Send + 'static,
{
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let mut header_end: Option<usize> = None;

    while buf.len() < 16384 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    header_end = Some(pos);
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let h_end = match header_end {
        Some(p) => p,
        None => return,
    };

    let headers_str = String::from_utf8_lossy(&buf[..h_end]).into_owned();
    let mut lines = headers_str.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");

    let mut content_length: usize = 0;
    for line in lines {
        if let Some(colon) = line.find(':') {
            let name = line[..colon].trim();
            if name.eq_ignore_ascii_case("Content-Length") {
                if let Ok(len) = line[colon + 1..].trim().parse::<usize>() {
                    content_length = len.min(8192);
                }
            }
        }
    }

    let body_start = h_end + 4;
    while buf.len() < body_start + content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() >= body_start + content_length {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let body_end = (body_start + content_length).min(buf.len());
    let body = String::from_utf8_lossy(&buf[body_start..body_end]);

    if method == "GET" && (path == "/" || path.starts_with("/?")) {
        send_http_response(stream, "200 OK", pairing_form_html());
    } else if method == "POST" && path == "/save" {
        let mut raw_url = String::new();
        for pair in body.split('&') {
            if let Some(eq) = pair.find('=') {
                let k = &pair[..eq];
                let v = &pair[eq + 1..];
                if k == "url" {
                    raw_url = url_decode(v);
                    break;
                }
            }
        }
        if let Some(clean_url) = normalize_devmode_url(&raw_url) {
            on_url(clean_url);
            send_http_response(stream, "200 OK", pairing_success_html());
        } else {
            send_http_response(stream, "400 Bad Request", pairing_error_html());
        }
    } else {
        send_http_response(stream, "404 Not Found", "<h1>404</h1>");
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < 4 {
        return None;
    }
    let mut i = 0;
    while i + 3 < buf.len() {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' && buf[i + 2] == b'\r' && buf[i + 3] == b'\n' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn send_http_response(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn pairing_form_html() -> &'static str {
    r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>SpotiRust — LG DevMode</title>
<style>
body{background:#121212;color:#f1f1f1;font-family:sans-serif;margin:0;padding:24px;display:flex;justify-content:center}
.card{max-width:460px;width:100%;background:#1e1e1e;border-radius:14px;padding:22px;box-sizing:border-box}
h1{font-size:20px;margin:0 0 12px}
p{font-size:14px;color:#b8b8b8;line-height:1.45}
input{width:100%;box-sizing:border-box;padding:12px;border-radius:8px;border:1px solid #383838;background:#121212;color:#fff;font-size:15px;margin:12px 0}
button{width:100%;padding:13px;border:0;border-radius:8px;background:#1db954;color:#000;font-size:16px;font-weight:bold;cursor:pointer}
</style>
</head>
<body>
<div class="card">
<h1>LG DevMode Auto-Renew</h1>
<p>Paste your <code>ResetDevModeSession.dev</code> URL or hex <code>sessionToken</code>.</p>
<form method="POST" action="/save">
<input type="text" name="url" placeholder="ResetDevModeSession URL or sessionToken" required>
<button type="submit">Save &amp; Renew</button>
</form>
</div>
</body>
</html>"#
}

fn pairing_success_html() -> &'static str {
    r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>SpotiRust — Saved</title>
<style>
body{background:#121212;color:#f1f1f1;font-family:sans-serif;margin:0;padding:24px;display:flex;justify-content:center}
.card{max-width:460px;width:100%;background:#1e1e1e;border-radius:14px;padding:22px;box-sizing:border-box}
h1{font-size:20px;color:#1db954;margin:0 0 12px}
p{font-size:14px;color:#d0d0d0;line-height:1.45}
</style>
</head>
<body>
<div class="card">
<h1>DevMode URL Saved</h1>
<p>SpotiRust on your TV is renewing the LG DevMode session. You can close this page.</p>
</div>
</body>
</html>"#
}

fn pairing_error_html() -> &'static str {
    r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>SpotiRust — Invalid URL</title>
<style>
body{background:#121212;color:#f1f1f1;font-family:sans-serif;margin:0;padding:24px;display:flex;justify-content:center}
.card{max-width:460px;width:100%;background:#1e1e1e;border-radius:14px;padding:22px;box-sizing:border-box}
h1{font-size:20px;color:#ff5252;margin:0 0 12px}
p{font-size:14px;color:#d0d0d0;line-height:1.45}
a{color:#1db954}
</style>
</head>
<body>
<div class="card">
<h1>Invalid DevMode URL</h1>
<p>Expected a <code>ResetDevModeSession.dev?sessionToken=...</code> URL or 32–128 char hex token.</p>
<p><a href="/">Try again</a></p>
</div>
</body>
</html>"#
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_core::http::MockHttpClient;

    #[test]
    fn test_url_decode() {
        assert_eq!(url_decode("hello+world"), "hello world");
        assert_eq!(url_decode("a%3Db%26c%3D1"), "a=b&c=1");
    }

    #[test]
    fn test_normalize_and_redact_devmode_url() {
        let token = "0123456789abcdef0123456789abcdef";
        let expected = format!(
            concat!(
                "https",
                "://",
                "developer.lge.com",
                "/secure/ResetDevModeSession.dev?sessionToken={}"
            ),
            token
        );
        assert_eq!(normalize_devmode_url(token).as_deref(), Some(expected.as_str()));
        assert_eq!(
            normalize_devmode_url(&format!("  {}  ", expected)).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(normalize_devmode_url("shorttoken"), None);
        assert_eq!(
            normalize_devmode_url(concat!("https", "://", "example.com/")),
            None
        );

        let redacted = redact_devmode_url(&expected);
        assert!(!redacted.contains(token));
        assert!(redacted.contains("<REDACTED>"));
    }

    #[test]
    fn test_devmode_renewer_startup_and_redacted_debug() {
        let token = "abcdef0123456789abcdef0123456789";
        let mut renewer = DevModeRenewer::with_interval(token, Duration::from_secs(3600));
        assert!(renewer.is_configured());
        assert!(renewer.should_renew());

        let dbg = format!("{:?}", renewer);
        assert!(!dbg.contains(token), "Debug output must never leak token");

        let mock = MockHttpClient::new();
        mock.stub("ResetDevModeSession.dev", 200, Vec::new(), b"OK".to_vec());
        let res = renewer.tick(&mock).expect("should renew on startup");
        assert_eq!(res.unwrap(), DevModeRenewStatus::Renewed);
        assert!(!renewer.should_renew());
        assert!(renewer.tick(&mock).is_none());
    }
}
