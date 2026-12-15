//! Zero-dependency HTTP client with dynamic `libcurl.so.4` FFI, keep-alive handle pool
//! (capped at 12 handles) with shared `CURLSH` DNS/TLS session cache, concurrency limiter
//! (`max_in_flight = 12`), low-speed stall detection, `Content-Length` pre-allocation,
//! hard response byte/header caps, safe redirect policy, and mockable transport trait.

use crate::error::{Error, Result};
use crate::json::JsonValue;
use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::fmt;
use std::os::raw::{c_char, c_int, c_long, c_ulong};
use std::path::Path;
use std::sync::{Condvar, Mutex, Once};
use std::time::{SystemTime, UNIX_EPOCH};

static CURL_GLOBAL_INIT_ONCE: Once = Once::new();

pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 6_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_LOW_SPEED_LIMIT_BPS: i64 = 512;
pub const DEFAULT_LOW_SPEED_TIME_SECS: i64 = 8;
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 6 * 1024 * 1024;
pub const MAX_RESPONSE_HEADERS: usize = 128;
pub const MAX_HEADER_LINE_BYTES: usize = 4096;
pub const MAX_POOL_HANDLES: usize = 12;
pub const MAX_IN_FLIGHT: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
}

#[derive(Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub max_response_bytes: usize,
}

fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("x-api-key")
        || name.eq_ignore_ascii_case("proxy-authorization")
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                if is_sensitive_header(k) {
                    (k.as_str(), "<redacted>")
                } else {
                    (k.as_str(), v.as_str())
                }
            })
            .collect();
        let body_summary = self
            .body
            .as_ref()
            .map(|b| format!("<{} bytes>", b.len()));
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("body", &body_summary)
            .field("timeout_ms", &self.timeout_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl HttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    pub fn post(url: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: Vec::new(),
            body: Some(body),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    pub fn post_json(url: impl Into<String>, body: impl Into<String>) -> Self {
        Self::post(url, body.into().into_bytes())
            .with_header("Content-Type", "application/json")
    }

    pub fn post_form(url: impl Into<String>, params: &[(&str, &str)]) -> Self {
        let encoded = build_query(params);
        Self::post(url, encoded.into_bytes())
            .with_header("Content-Type", "application/x-www-form-urlencoded")
    }

    pub fn put(url: impl Into<String>, body: Option<Vec<u8>>) -> Self {
        Self {
            method: HttpMethod::Put,
            url: url.into(),
            headers: Vec::new(),
            body,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    pub fn put_json(url: impl Into<String>, body: impl Into<String>) -> Self {
        Self::put(url, Some(body.into().into_bytes()))
            .with_header("Content-Type", "application/json")
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Delete,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    pub fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    pub fn with_bearer(self, token: &str) -> Self {
        self.with_header("Authorization", format!("Bearer {}", token))
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_connect_timeout_ms(mut self, connect_timeout_ms: u64) -> Self {
        self.connect_timeout_ms = connect_timeout_ms;
        self
    }

    pub fn with_max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes;
        self
    }
}

fn should_follow_redirects(req: &HttpRequest) -> bool {
    if req.method != HttpMethod::Get {
        return false;
    }
    !req.headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
}

struct WriteState {
    buf: Vec<u8>,
    max_bytes: usize,
    exceeded: bool,
}

impl WriteState {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
            exceeded: false,
        }
    }

    fn reserve_hint(&mut self, content_length: usize) {
        if self.buf.is_empty() && content_length > 0 && content_length <= self.max_bytes {
            // Cap upfront pre-allocation at 256 KiB so untrusted Content-Length headers
            // cannot trigger a large allocation before body bytes actually arrive.
            self.buf.reserve(content_length.min(256 * 1024));
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> bool {
        match self.buf.len().checked_add(chunk.len()) {
            Some(new_len) if new_len <= self.max_bytes => {
                self.buf.extend_from_slice(chunk);
                true
            }
            _ => {
                self.exceeded = true;
                false
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header_ci(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn retry_after_secs(&self) -> Option<u64> {
        if let Some(raw) = self.header_ci("Retry-After").map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(secs) = raw.parse::<u64>() {
                return Some(secs);
            }
            if let Ok(f) = raw.parse::<f64>() {
                if f.is_finite() && f >= 0.0 {
                    return Some(f.ceil() as u64);
                }
                return None;
            }
            let target_epoch = parse_http_date_epoch(raw)?;
            let now_epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            return Some(target_epoch.saturating_sub(now_epoch));
        }
        // Fallback adapted from librespot: Fastly CDN (`*.scdn.co`) rate-limit reset epoch
        if let Some(raw) = self
            .header_ci("Fastly-RateLimit-Reset")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(target) = raw.parse::<u64>() {
                let now_epoch = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                // Handle both epoch seconds and epoch milliseconds
                let target_secs = if target > 10_000_000_000 {
                    target / 1000
                } else {
                    target
                };
                return Some(target_secs.saturating_sub(now_epoch));
            }
        }
        None
    }

    /// Zero-copy UTF-8 view of the response body.
    pub fn as_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.body).map_err(|e| Error::Decode(e.to_string()))
    }

    pub fn text(&self) -> Result<String> {
        self.as_str().map(String::from)
    }

    pub fn json(&self) -> Result<JsonValue> {
        let s = self.as_str()?;
        JsonValue::parse(s)
    }
}

/// Parses an RFC 7231 IMF-fixdate (`Mon, 14 Dec 2026 20:10:00 GMT`) into UNIX epoch seconds.
fn parse_http_date_epoch(raw: &str) -> Option<u64> {
    // Expected: "Day, DD Mon YYYY HH:MM:SS GMT" (zero-alloc iterator)
    let mut parts = raw.split_whitespace();
    let _dow = parts.next()?;
    let day_s = parts.next()?;
    let mon_s = parts.next()?;
    let year_s = parts.next()?;
    let hms_s = parts.next()?;
    let tz = parts.next()?;
    if parts.next().is_some() || !tz.eq_ignore_ascii_case("GMT") {
        return None;
    }
    let day: u32 = day_s.parse().ok()?;
    let month: u32 = match mon_s {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = year_s.parse().ok()?;
    if year < 1970 || day == 0 || day > 31 {
        return None;
    }
    let mut hms = hms_s.split(':');
    let hour: u64 = hms.next()?.parse().ok()?;
    let min: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some() || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse (days since 1970-01-01)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Pluggable transport trait so API/Auth/Lyrics clients can be unit-tested offline.
pub trait HttpTransport: Send + Sync {
    fn execute(&self, req: &HttpRequest) -> Result<HttpResponse>;
}

/// Appends RFC 3986 percent-encoded `input` directly into `out` without intermediate allocations.
pub fn url_encode_into(input: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.reserve(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
}

/// RFC 3986 percent-encoding for URL query keys/values and path segments.
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    url_encode_into(input, &mut out);
    out
}

/// Encodes `(key, value)` pairs into an `a=1&b=2` query string.
pub fn build_query(params: &[(&str, &str)]) -> String {
    let cap: usize = params.iter().map(|(k, v)| k.len() + v.len() + 2).sum();
    let mut out = String::with_capacity(cap);
    for (i, (k, v)) in params.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        url_encode_into(k, &mut out);
        out.push('=');
        url_encode_into(v, &mut out);
    }
    out
}

/// Ergonomic URL query string builder.
#[derive(Debug, Default, Clone)]
pub struct QueryBuilder {
    pairs: Vec<(String, String)>,
}

impl QueryBuilder {
    pub fn new() -> Self {
        Self { pairs: Vec::new() }
    }

    pub fn param(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.pairs.push((key.into(), value.into()));
        self
    }

    pub fn param_opt(mut self, key: impl Into<String>, value: Option<&str>) -> Self {
        if let Some(v) = value {
            self.pairs.push((key.into(), v.to_string()));
        }
        self
    }

    pub fn finish(&self) -> String {
        let cap: usize = self.pairs.iter().map(|(k, v)| k.len() + v.len() + 2).sum();
        let mut out = String::with_capacity(cap);
        for (i, (k, v)) in self.pairs.iter().enumerate() {
            if i > 0 {
                out.push('&');
            }
            url_encode_into(k, &mut out);
            out.push('=');
            url_encode_into(v, &mut out);
        }
        out
    }

    pub fn build_url(&self, base: &str) -> String {
        if self.pairs.is_empty() {
            return base.to_string();
        }
        let qcap: usize = self.pairs.iter().map(|(k, v)| k.len() + v.len() + 2).sum();
        let mut out = String::with_capacity(base.len() + 1 + qcap);
        out.push_str(base);
        out.push(if base.contains('?') { '&' } else { '?' });
        for (i, (k, v)) in self.pairs.iter().enumerate() {
            if i > 0 {
                out.push('&');
            }
            url_encode_into(k, &mut out);
            out.push('=');
            url_encode_into(v, &mut out);
        }
        out
    }
}

/// Counting semaphore limiting concurrent in-flight HTTP requests.
pub struct ConcurrencyLimiter {
    max: usize,
    state: Mutex<usize>,
    cvar: Condvar,
}

pub struct InFlightGuard<'a> {
    limiter: &'a ConcurrencyLimiter,
}

impl<'a> Drop for InFlightGuard<'a> {
    fn drop(&mut self) {
        let mut count = self.limiter.state.lock().unwrap_or_else(|e| e.into_inner());
        if *count > 0 {
            *count -= 1;
        }
        self.limiter.cvar.notify_one();
    }
}

impl ConcurrencyLimiter {
    pub fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            state: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    pub fn acquire(&self) -> InFlightGuard<'_> {
        let mut count = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while *count >= self.max {
            count = self.cvar.wait(count).unwrap_or_else(|e| e.into_inner());
        }
        *count += 1;
        InFlightGuard { limiter: self }
    }

    pub fn current_in_flight(&self) -> usize {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Offline mock HTTP client for unit tests.
#[derive(Default)]
pub struct MockHttpClient {
    routes: Mutex<HashMap<String, HttpResponse>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl MockHttpClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stub(
        &self,
        url_substring: impl Into<String>,
        status: u16,
        headers: Vec<(String, String)>,
        body: impl Into<Vec<u8>>,
    ) {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                url_substring.into(),
                HttpResponse {
                    status,
                    headers,
                    body: body.into(),
                },
            );
    }

    pub fn recorded_requests(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl HttpTransport for MockHttpClient {
    fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.clone());
        let routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, resp)) = routes
            .iter()
            .filter(|(needle, _)| req.url.contains(needle.as_str()))
            .max_by_key(|(needle, _)| needle.len())
        {
            return Ok(resp.clone());
        }
        Err(Error::Network(format!("No mock route for {}", req.url)))
    }
}

struct PooledHandle(*mut c_void);
unsafe impl Send for PooledHandle {}

/// Pure-`std` ABI-independent mutex slot for `libcurl` `CURLSH` lock/unlock callbacks.
struct RawShareLock {
    locked: Mutex<bool>,
    cvar: Condvar,
}

impl RawShareLock {
    fn new() -> Self {
        Self {
            locked: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }

    fn lock(&self) {
        let mut guard = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        while *guard {
            guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        *guard = true;
    }

    fn unlock(&self) {
        let mut guard = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        *guard = false;
        self.cvar.notify_one();
    }
}

struct ShareLockTable {
    locks: [RawShareLock; 8],
}

impl ShareLockTable {
    fn new() -> Box<Self> {
        Box::new(Self {
            locks: [
                RawShareLock::new(),
                RawShareLock::new(),
                RawShareLock::new(),
                RawShareLock::new(),
                RawShareLock::new(),
                RawShareLock::new(),
                RawShareLock::new(),
                RawShareLock::new(),
            ],
        })
    }
}

unsafe extern "C" fn curl_share_lock_cb(
    _handle: *mut c_void,
    data: c_int,
    _access: c_int,
    userptr: *mut c_void,
) {
    if !userptr.is_null() {
        let table = &*(userptr as *const ShareLockTable);
        let idx = (data as usize) % table.locks.len();
        table.locks[idx].lock();
    }
}

unsafe extern "C" fn curl_share_unlock_cb(
    _handle: *mut c_void,
    data: c_int,
    userptr: *mut c_void,
) {
    if !userptr.is_null() {
        let table = &*(userptr as *const ShareLockTable);
        let idx = (data as usize) % table.locks.len();
        table.locks[idx].unlock();
    }
}

/// Production HTTP client backed by dynamically loaded `libcurl.so.4`.
pub struct HttpClient {
    _lib: *mut c_void,
    easy_init: unsafe extern "C" fn() -> *mut c_void,
    easy_reset: Option<unsafe extern "C" fn(*mut c_void)>,
    easy_cleanup: unsafe extern "C" fn(*mut c_void),
    easy_setopt: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int,
    easy_perform: unsafe extern "C" fn(*mut c_void) -> c_int,
    easy_getinfo: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int,
    slist_append: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    slist_free_all: unsafe extern "C" fn(*mut c_void),
    share_handle: *mut c_void,
    share_cleanup: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    _share_locks: Option<Box<ShareLockTable>>,
    pool: Mutex<Vec<PooledHandle>>,
    limiter: ConcurrencyLimiter,
    ca_bundle: Option<CString>,
}

unsafe impl Send for HttpClient {}
unsafe impl Sync for HttpClient {}

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Unified transfer buffer passed via a single `*mut TransferState` to both
/// `CURLOPT_WRITEDATA` and `CURLOPT_HEADERDATA` so libcurl's sequential callbacks
/// never construct aliased `&mut` references.
struct TransferState {
    write: WriteState,
    headers: Vec<(String, String)>,
}

unsafe extern "C" fn curl_write_cb(
    ptr: *const u8,
    size: usize,
    nmemb: usize,
    userdata: *mut c_void,
) -> usize {
    let total = match size.checked_mul(nmemb) {
        Some(n) => n,
        None => return 0,
    };
    if ptr.is_null() || userdata.is_null() {
        return 0;
    }
    let state = &mut *(userdata as *mut TransferState);
    let chunk = std::slice::from_raw_parts(ptr, total);
    if state.write.push_chunk(chunk) {
        total
    } else {
        0
    }
}

fn push_header_line(headers: &mut Vec<(String, String)>, raw: &[u8]) {
    if raw.len() > MAX_HEADER_LINE_BYTES {
        return;
    }
    if let Ok(line) = std::str::from_utf8(raw) {
        let trimmed = line.trim_end_matches(|c| c == '\r' || c == '\n');
        if trimmed.starts_with("HTTP/") {
            headers.clear();
            return;
        }
        if headers.len() >= MAX_RESPONSE_HEADERS {
            return;
        }
        if let Some(colon) = trimmed.find(':') {
            let k = trimmed[..colon].trim();
            let v = trimmed[colon + 1..].trim();
            if !k.is_empty() {
                headers.push((k.to_string(), v.to_string()));
            }
        }
    }
}

unsafe extern "C" fn curl_header_cb(
    ptr: *const u8,
    size: usize,
    nmemb: usize,
    userdata: *mut c_void,
) -> usize {
    let total = match size.checked_mul(nmemb) {
        Some(n) => n,
        None => return 0,
    };
    if ptr.is_null() || userdata.is_null() {
        return 0;
    }
    let state = &mut *(userdata as *mut TransferState);
    let raw = std::slice::from_raw_parts(ptr, total);
    let prev_len = state.headers.len();
    push_header_line(&mut state.headers, raw);
    if state.headers.len() > prev_len {
        if let Some((k, v)) = state.headers.last() {
            if k.eq_ignore_ascii_case("Content-Length") {
                if let Ok(cl) = v.parse::<usize>() {
                    state.write.reserve_hint(cl);
                }
            }
        }
    }
    total
}

fn find_ca_bundle() -> Option<CString> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("cacert.pem"));
        }
    }
    for p in [
        "cacert.pem",
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/ssl/cert.pem",
        "/usr/share/ca-certificates/cacert.pem",
    ] {
        candidates.push(Path::new(p).to_path_buf());
    }
    for c in candidates {
        if c.is_file() {
            if let Some(s) = c.to_str() {
                if let Ok(cs) = CString::new(s) {
                    return Some(cs);
                }
            }
        }
    }
    None
}

impl HttpClient {
    pub fn new() -> Result<Self> {
        Self::try_load()
    }

    #[cfg(unix)]
    pub fn try_load() -> Result<Self> {
        unsafe {
            let mut handle = std::ptr::null_mut();
            for name in [b"libcurl.so.4\0" as &[u8], b"libcurl.so\0" as &[u8]] {
                handle = dlopen(name.as_ptr() as *const c_char, 1); // RTLD_LAZY
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err(Error::Network("Failed to dlopen libcurl.so.4".into()));
            }
            macro_rules! load_sym {
                ($sym:expr, $ty:ty) => {{
                    let cs = CString::new($sym)
                        .map_err(|_| Error::InvalidInput(format!("NUL in symbol {}", $sym)))?;
                    let p = dlsym(handle, cs.as_ptr());
                    if p.is_null() {
                        return Err(Error::Network(format!("Missing libcurl symbol {}", $sym)));
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            let global_init = load_sym!("curl_global_init", unsafe extern "C" fn(c_long) -> c_int);
            CURL_GLOBAL_INIT_ONCE.call_once(|| {
                let _ = global_init(3); // CURL_GLOBAL_ALL
            });
            let reset_ptr = dlsym(handle, b"curl_easy_reset\0".as_ptr() as *const c_char);
            let easy_reset = if reset_ptr.is_null() {
                None
            } else {
                Some(std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void),
                >(reset_ptr))
            };
            let share_init_ptr = dlsym(handle, b"curl_share_init\0".as_ptr() as *const c_char);
            let share_setopt_ptr = dlsym(handle, b"curl_share_setopt\0".as_ptr() as *const c_char);
            let share_cleanup_ptr = dlsym(handle, b"curl_share_cleanup\0".as_ptr() as *const c_char);
            let (share_handle, share_cleanup, share_locks) = if !share_init_ptr.is_null()
                && !share_setopt_ptr.is_null()
                && !share_cleanup_ptr.is_null()
            {
                let share_init: unsafe extern "C" fn() -> *mut c_void =
                    std::mem::transmute(share_init_ptr);
                let share_setopt: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int =
                    std::mem::transmute(share_setopt_ptr);
                let share_cleanup_fn: unsafe extern "C" fn(*mut c_void) -> c_int =
                    std::mem::transmute(share_cleanup_ptr);
                let sh = share_init();
                if !sh.is_null() {
                    let locks = ShareLockTable::new();
                    let locks_ptr = (&*locks as *const ShareLockTable) as *mut c_void;
                    // CURLSHOPT_LOCKFUNC = 3, CURLSHOPT_UNLOCKFUNC = 4, CURLSHOPT_USERDATA = 5
                    // CURLSHOPT_SHARE = 1; CURL_LOCK_DATA_DNS = 3, CURL_LOCK_DATA_SSL_SESSION = 4
                    let _ = share_setopt(sh, 3, curl_share_lock_cb as *const c_void);
                    let _ = share_setopt(sh, 4, curl_share_unlock_cb as *const c_void);
                    let _ = share_setopt(sh, 5, locks_ptr as *const c_void);
                    let _ = share_setopt(sh, 1, 3 as c_int); // CURL_LOCK_DATA_DNS
                    let _ = share_setopt(sh, 1, 4 as c_int); // CURL_LOCK_DATA_SSL_SESSION
                    (sh, Some(share_cleanup_fn), Some(locks))
                } else {
                    (std::ptr::null_mut(), None, None)
                }
            } else {
                (std::ptr::null_mut(), None, None)
            };
            Ok(Self {
                _lib: handle,
                easy_init: load_sym!("curl_easy_init", unsafe extern "C" fn() -> *mut c_void),
                easy_reset,
                easy_cleanup: load_sym!("curl_easy_cleanup", unsafe extern "C" fn(*mut c_void)),
                easy_setopt: load_sym!(
                    "curl_easy_setopt",
                    unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int
                ),
                easy_perform: load_sym!(
                    "curl_easy_perform",
                    unsafe extern "C" fn(*mut c_void) -> c_int
                ),
                easy_getinfo: load_sym!(
                    "curl_easy_getinfo",
                    unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int
                ),
                slist_append: load_sym!(
                    "curl_slist_append",
                    unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void
                ),
                slist_free_all: load_sym!(
                    "curl_slist_free_all",
                    unsafe extern "C" fn(*mut c_void)
                ),
                share_handle,
                share_cleanup,
                _share_locks: share_locks,
                pool: Mutex::new(Vec::with_capacity(MAX_POOL_HANDLES)),
                limiter: ConcurrencyLimiter::new(MAX_IN_FLIGHT),
                ca_bundle: find_ca_bundle(),
            })
        }
    }

    #[cfg(not(unix))]
    pub fn try_load() -> Result<Self> {
        Err(Error::Network(
            "libcurl FFI is only supported on Unix targets".into(),
        ))
    }

    /// Returns the number of warm `CURL*` handles currently idle in the pool.
    pub fn pooled_handles(&self) -> usize {
        self.pool
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn acquire_handle(&self) -> Result<*mut c_void> {
        {
            let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = guard.pop() {
                return Ok(h.0);
            }
        }
        let h = unsafe { (self.easy_init)() };
        if h.is_null() {
            Err(Error::Network("curl_easy_init returned null".into()))
        } else {
            Ok(h)
        }
    }

    fn release_handle(&self, h: *mut c_void) {
        if let Some(reset) = self.easy_reset {
            // Reset outside the pool mutex so concurrent threads never block on libcurl cleanup.
            unsafe {
                reset(h);
            }
            let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < MAX_POOL_HANDLES {
                guard.push(PooledHandle(h));
                return;
            }
        }
        unsafe {
            (self.easy_cleanup)(h);
        }
    }

    unsafe fn append_header_raw(&self, slist: &mut *mut c_void, ptr: *const c_char) -> Result<()> {
        let next = (self.slist_append)(*slist, ptr);
        if next.is_null() {
            if !(*slist).is_null() {
                (self.slist_free_all)(*slist);
                *slist = std::ptr::null_mut();
            }
            return Err(Error::Network("curl_slist_append returned null".into()));
        }
        *slist = next;
        Ok(())
    }

    pub fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse> {
        let mut req = HttpRequest::get(url);
        for &(k, v) in headers {
            req = req.with_header(k, v);
        }
        self.execute(&req)
    }

    pub fn post(&self, url: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<HttpResponse> {
        let mut req = HttpRequest::post(url, body.to_vec());
        for &(k, v) in headers {
            req = req.with_header(k, v);
        }
        self.execute(&req)
    }

    pub fn put(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<HttpResponse> {
        let mut req = HttpRequest::put(url, body.map(|b| b.to_vec()));
        for &(k, v) in headers {
            req = req.with_header(k, v);
        }
        self.execute(&req)
    }

    pub fn delete(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse> {
        let mut req = HttpRequest::delete(url);
        for &(k, v) in headers {
            req = req.with_header(k, v);
        }
        self.execute(&req)
    }

    pub fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
        let _slot = self.limiter.acquire();
        unsafe {
            let curl = self.acquire_handle()?;
            let c_url = match CString::new(req.url.as_str()) {
                Ok(u) => u,
                Err(_) => {
                    self.release_handle(curl);
                    return Err(Error::InvalidInput("NUL byte in URL".into()));
                }
            };
            let has_custom_ua = req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("User-Agent"));
            const DEFAULT_UA: &[u8] = b"SpotiRust/0.1 (LG webOS 3.5; SmartTV)\0";
            const EMPTY_CSTR: &[u8] = b"\0";
            const PUT_CSTR: &[u8] = b"PUT\0";
            const DELETE_CSTR: &[u8] = b"DELETE\0";
            const CL_ZERO_CSTR: &[u8] = b"Content-Length: 0\0";
            const EXPECT_EMPTY_CSTR: &[u8] = b"Expect:\0";
            let empty_body: [u8; 0] = [];

            if !self.share_handle.is_null() {
                (self.easy_setopt)(curl, 10100, self.share_handle as *const c_void); // CURLOPT_SHARE
            }
            (self.easy_setopt)(curl, 10002, c_url.as_ptr() as *const c_void); // CURLOPT_URL
            if !has_custom_ua {
                (self.easy_setopt)(curl, 10018, DEFAULT_UA.as_ptr() as *const c_void); // CURLOPT_USERAGENT
            }
            let follow: c_long = if should_follow_redirects(req) { 1 } else { 0 };
            (self.easy_setopt)(curl, 52, follow); // CURLOPT_FOLLOWLOCATION
            (self.easy_setopt)(curl, 68, 10 as c_long); // CURLOPT_MAXREDIRS
            (self.easy_setopt)(curl, 181, 3 as c_long); // CURLOPT_PROTOCOLS = CURLPROTO_HTTP | CURLPROTO_HTTPS
            (self.easy_setopt)(curl, 182, 3 as c_long); // CURLOPT_REDIR_PROTOCOLS = CURLPROTO_HTTP | CURLPROTO_HTTPS
            (self.easy_setopt)(curl, 10102, EMPTY_CSTR.as_ptr() as *const c_void); // CURLOPT_ACCEPT_ENCODING
            (self.easy_setopt)(curl, 99, 1 as c_long); // CURLOPT_NOSIGNAL
            (self.easy_setopt)(curl, 75, 0 as c_long); // CURLOPT_FORBID_REUSE = 0 (keep-alive)
            (self.easy_setopt)(curl, 71, 4 as c_long); // CURLOPT_MAXCONNECTS = 4 (bounded RSS)
            (self.easy_setopt)(curl, 84, 4 as c_long); // CURLOPT_HTTP_VERSION = CURL_HTTP_VERSION_2TLS
            (self.easy_setopt)(curl, 92, 300 as c_long); // CURLOPT_DNS_CACHE_TIMEOUT = 300s
            (self.easy_setopt)(curl, 121, 1 as c_long); // CURLOPT_TCP_NODELAY = 1
            (self.easy_setopt)(curl, 213, 1 as c_long); // CURLOPT_TCP_KEEPALIVE = 1
            (self.easy_setopt)(curl, 214, 30 as c_long); // CURLOPT_TCP_KEEPIDLE = 30s
            (self.easy_setopt)(curl, 215, 15 as c_long); // CURLOPT_TCP_KEEPINTVL = 15s
            (self.easy_setopt)(curl, 19, DEFAULT_LOW_SPEED_LIMIT_BPS as c_long); // CURLOPT_LOW_SPEED_LIMIT
            (self.easy_setopt)(curl, 20, DEFAULT_LOW_SPEED_TIME_SECS as c_long); // CURLOPT_LOW_SPEED_TIME
            if let Some(ref ca) = self.ca_bundle {
                (self.easy_setopt)(curl, 10065, ca.as_ptr() as *const c_void); // CURLOPT_CAINFO
            }
            (self.easy_setopt)(curl, 64, 1 as c_long); // CURLOPT_SSL_VERIFYPEER
            (self.easy_setopt)(curl, 81, 2 as c_long); // CURLOPT_SSL_VERIFYHOST
            let timeout_clong = req.timeout_ms.min(c_long::MAX as u64) as c_long;
            let connect_clong = req.connect_timeout_ms.min(c_long::MAX as u64) as c_long;
            (self.easy_setopt)(curl, 155, timeout_clong); // CURLOPT_TIMEOUT_MS
            (self.easy_setopt)(curl, 156, connect_clong); // CURLOPT_CONNECTTIMEOUT_MS

            let mut slist: *mut c_void = std::ptr::null_mut();
            let mut has_content_len = false;
            let mut hdr_buf: Vec<u8> = if req.headers.is_empty() {
                Vec::new()
            } else {
                Vec::with_capacity(128)
            };
            for (k, v) in &req.headers {
                if k.as_bytes().iter().any(|&b| b == b'\r' || b == b'\n')
                    || v.as_bytes().iter().any(|&b| b == b'\r' || b == b'\n')
                {
                    if !slist.is_null() {
                        (self.slist_free_all)(slist);
                    }
                    self.release_handle(curl);
                    return Err(Error::InvalidInput("CR/LF not allowed in HTTP header".into()));
                }
                if k.as_bytes().contains(&0) || v.as_bytes().contains(&0) {
                    if !slist.is_null() {
                        (self.slist_free_all)(slist);
                    }
                    self.release_handle(curl);
                    return Err(Error::InvalidInput(
                        "NUL byte not allowed in HTTP header".into(),
                    ));
                }
                if k.eq_ignore_ascii_case("Content-Length") {
                    has_content_len = true;
                }
                hdr_buf.clear();
                hdr_buf.extend_from_slice(k.as_bytes());
                hdr_buf.extend_from_slice(b": ");
                hdr_buf.extend_from_slice(v.as_bytes());
                hdr_buf.push(0);
                let next = (self.slist_append)(slist, hdr_buf.as_ptr() as *const c_char);
                if next.is_null() {
                    if !slist.is_null() {
                        (self.slist_free_all)(slist);
                    }
                    self.release_handle(curl);
                    return Err(Error::Network("curl_slist_append failed".into()));
                }
                slist = next;
            }

            match req.method {
                HttpMethod::Get => {}
                HttpMethod::Post => {
                    (self.easy_setopt)(curl, 47, 1 as c_long); // CURLOPT_POST
                    match &req.body {
                        Some(body) if !body.is_empty() => {
                            (self.easy_setopt)(curl, 10015, body.as_ptr() as *const c_void);
                            (self.easy_setopt)(curl, 60, body.len() as c_long);
                            // Suppress `Expect: 100-continue` 1000ms stall on libcurl 7.x (webOS 3.5)
                            if let Err(e) = self.append_header_raw(&mut slist, EXPECT_EMPTY_CSTR.as_ptr() as *const c_char) {
                                self.release_handle(curl);
                                return Err(e);
                            }
                        }
                        _ => {
                            (self.easy_setopt)(
                                curl,
                                10015,
                                empty_body.as_ptr() as *const c_void,
                            );
                            (self.easy_setopt)(curl, 60, 0 as c_long);
                            if !has_content_len {
                                if let Err(e) = self.append_header_raw(&mut slist, CL_ZERO_CSTR.as_ptr() as *const c_char) {
                                    self.release_handle(curl);
                                    return Err(e);
                                }
                            }
                        }
                    }
                }
                HttpMethod::Put => {
                    (self.easy_setopt)(curl, 10036, PUT_CSTR.as_ptr() as *const c_void); // CURLOPT_CUSTOMREQUEST
                    match &req.body {
                        Some(body) if !body.is_empty() => {
                            (self.easy_setopt)(curl, 10015, body.as_ptr() as *const c_void);
                            (self.easy_setopt)(curl, 60, body.len() as c_long);
                            if let Err(e) = self.append_header_raw(&mut slist, EXPECT_EMPTY_CSTR.as_ptr() as *const c_char) {
                                self.release_handle(curl);
                                return Err(e);
                            }
                        }
                        _ => {
                            (self.easy_setopt)(
                                curl,
                                10015,
                                empty_body.as_ptr() as *const c_void,
                            );
                            (self.easy_setopt)(curl, 60, 0 as c_long);
                            if !has_content_len {
                                if let Err(e) = self.append_header_raw(&mut slist, CL_ZERO_CSTR.as_ptr() as *const c_char) {
                                    self.release_handle(curl);
                                    return Err(e);
                                }
                            }
                        }
                    }
                }
                HttpMethod::Delete => {
                    (self.easy_setopt)(curl, 10036, DELETE_CSTR.as_ptr() as *const c_void); // CURLOPT_CUSTOMREQUEST
                    match &req.body {
                        Some(body) if !body.is_empty() => {
                            (self.easy_setopt)(curl, 10015, body.as_ptr() as *const c_void);
                            (self.easy_setopt)(curl, 60, body.len() as c_long);
                            if let Err(e) = self.append_header_raw(
                                &mut slist,
                                EXPECT_EMPTY_CSTR.as_ptr() as *const c_char,
                            ) {
                                self.release_handle(curl);
                                return Err(e);
                            }
                        }
                        _ => {
                            if !has_content_len {
                                if let Err(e) = self.append_header_raw(&mut slist, CL_ZERO_CSTR.as_ptr() as *const c_char) {
                                    self.release_handle(curl);
                                    return Err(e);
                                }
                            }
                        }
                    }
                }
            }

            if !slist.is_null() {
                (self.easy_setopt)(curl, 10023, slist as *const c_void); // CURLOPT_HTTPHEADER
            }

            let mut transfer = TransferState {
                write: WriteState::new(req.max_response_bytes),
                headers: Vec::with_capacity(16),
            };
            let transfer_ptr = (&mut transfer as *mut TransferState) as *const c_void;
            (self.easy_setopt)(curl, 20011, curl_write_cb as *const c_void); // CURLOPT_WRITEFUNCTION
            (self.easy_setopt)(curl, 10001, transfer_ptr); // CURLOPT_WRITEDATA
            (self.easy_setopt)(curl, 20079, curl_header_cb as *const c_void); // CURLOPT_HEADERFUNCTION
            (self.easy_setopt)(curl, 10029, transfer_ptr); // CURLOPT_HEADERDATA

            let code = (self.easy_perform)(curl);
            let mut status: c_long = 0;
            let _ = (self.easy_getinfo)(curl, 0x200002, &mut status as *mut c_long); // CURLINFO_RESPONSE_CODE
            if !slist.is_null() {
                (self.slist_free_all)(slist);
            }
            if transfer.write.exceeded {
                (self.easy_cleanup)(curl);
                return Err(Error::Network(
                    "response exceeded max_response_bytes".into(),
                ));
            }
            if code == 0 {
                self.release_handle(curl);
                Ok(HttpResponse {
                    status: status as u16,
                    headers: transfer.headers,
                    body: transfer.write.buf,
                })
            } else {
                (self.easy_cleanup)(curl);
                Err(Error::Network(format!("libcurl error {}", code as c_ulong)))
            }
        }
    }
}

impl HttpTransport for HttpClient {
    fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
        HttpClient::execute(self, req)
    }
}

impl Drop for HttpClient {
    fn drop(&mut self) {
        {
            let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            for h in guard.drain(..) {
                unsafe {
                    (self.easy_cleanup)(h.0);
                }
            }
        }
        if !self.share_handle.is_null() {
            if let Some(cleanup) = self.share_cleanup {
                unsafe {
                    let _ = cleanup(self.share_handle);
                }
            }
            self.share_handle = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_encode_and_query_builder() {
        assert_eq!(url_encode("hello world!"), "hello%20world%21");
        assert_eq!(url_encode("a-b_c.d~123"), "a-b_c.d~123");
        assert_eq!(url_encode("Привет"), "%D0%9F%D1%80%D0%B8%D0%B2%D0%B5%D1%82");

        let url = QueryBuilder::new()
            .param("q", "daft punk")
            .param("type", "track,album")
            .param_opt("market", Some("MD"))
            .param_opt("ignored", None)
            .build_url("https://api.spotify.com/v1/search");
        assert_eq!(
            url,
            "https://api.spotify.com/v1/search?q=daft%20punk&type=track%2Calbum&market=MD"
        );
    }

    #[test]
    fn test_response_headers_ci_and_retry_after() {
        let resp = HttpResponse {
            status: 429,
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("retry-after".into(), " 12 ".into()),
            ],
            body: br#"{"error":"rate_limited"}"#.to_vec(),
        };
        assert_eq!(resp.header_ci("content-type"), Some("application/json"));
        assert_eq!(resp.header_ci("RETRY-AFTER"), Some(" 12 "));
        assert_eq!(resp.retry_after_secs(), Some(12));
        assert_eq!(resp.text().unwrap(), r#"{"error":"rate_limited"}"#);

        // Fractional Retry-After rounds up cleanly
        let resp_float = HttpResponse {
            status: 429,
            headers: vec![("Retry-After".into(), "1.2".into())],
            body: Vec::new(),
        };
        assert_eq!(resp_float.retry_after_secs(), Some(2));

        // RFC 7231 HTTP-date parsing
        assert_eq!(
            parse_http_date_epoch("Thu, 01 Jan 1970 00:00:00 GMT"),
            Some(0)
        );
        assert_eq!(
            parse_http_date_epoch("Mon, 14 Dec 2026 20:10:00 GMT"),
            Some(1_797_279_000)
        );
        assert_eq!(parse_http_date_epoch("invalid date"), None);

        // Redirect status line resets previous hop headers
        let mut hdrs = Vec::new();
        push_header_line(&mut hdrs, b"HTTP/1.1 302 Found\r\n");
        push_header_line(&mut hdrs, b"Location: https://cdn.example/img.jpg\r\n");
        push_header_line(&mut hdrs, b"HTTP/1.1 200 OK\r\n");
        push_header_line(&mut hdrs, b"Content-Type: image/jpeg\r\n");
        assert_eq!(hdrs.len(), 1);
        assert_eq!(hdrs[0].0, "Content-Type");
    }

    #[test]
    fn test_http_request_debug_redacts_secrets_and_body() {
        let req = HttpRequest::post_json("https://api.spotify.com/v1/me/player", r#"{"secret":"pw"}"#)
            .with_bearer("secret_bearer_token_123")
            .with_header("Cookie", "sp_dc=super_secret_cookie")
            .with_header("X-API-Key", "api_key_999")
            .with_header("Proxy-Authorization", "Basic dXNlcjpwYXNz")
            .with_header("Accept", "application/json");
        let dbg = format!("{:?}", req);
        assert!(!dbg.contains("secret_bearer_token_123"));
        assert!(!dbg.contains("super_secret_cookie"));
        assert!(!dbg.contains("api_key_999"));
        assert!(!dbg.contains("Basic dXNlcjpwYXNz"));
        assert!(!dbg.contains("pw"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("<15 bytes>"));
        assert!(dbg.contains("application/json"));
    }

    #[test]
    fn test_response_byte_cap_and_header_cap_and_redirect_policy() {
        // Response byte cap helper
        let mut ws = WriteState::new(10);
        assert!(ws.push_chunk(b"123456"));
        assert!(!ws.exceeded);
        assert!(ws.push_chunk(b"7890"));
        assert!(!ws.exceeded);
        assert!(!ws.push_chunk(b"X"));
        assert!(ws.exceeded);
        assert_eq!(ws.buf, b"1234567890");

        // Header line cap and max header count
        let mut hdrs = Vec::new();
        let huge_line = format!("X-Huge: {}\r\n", "a".repeat(MAX_HEADER_LINE_BYTES));
        push_header_line(&mut hdrs, huge_line.as_bytes());
        assert!(hdrs.is_empty());
        for i in 0..(MAX_RESPONSE_HEADERS + 20) {
            let line = format!("X-H-{}: v\r\n", i);
            push_header_line(&mut hdrs, line.as_bytes());
        }
        assert_eq!(hdrs.len(), MAX_RESPONSE_HEADERS);

        // Redirect policy
        assert!(should_follow_redirects(&HttpRequest::get("https://i.scdn.co/img.jpg")));
        assert!(!should_follow_redirects(
            &HttpRequest::get("https://api.spotify.com/v1/me").with_bearer("tok")
        ));
        assert!(!should_follow_redirects(&HttpRequest::post(
            "https://api.spotify.com/v1/me/player/next",
            Vec::new()
        )));
        assert!(!should_follow_redirects(&HttpRequest::put(
            "https://api.spotify.com/v1/me/player/play",
            None
        )));
        assert!(!should_follow_redirects(&HttpRequest::delete(
            "https://api.spotify.com/v1/me/tracks"
        )));
    }

    #[test]
    fn test_mock_http_client_and_limiter() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/v1/me",
            200,
            vec![("X-Test".into(), "ok".into())],
            b"{\"id\":\"u1\"}".to_vec(),
        );
        let req = HttpRequest::get("https://api.spotify.com/v1/me").with_bearer("tok");
        let resp = mock.execute(&req).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header_ci("x-test"), Some("ok"));
        assert_eq!(mock.recorded_requests().len(), 1);

        let limiter = ConcurrencyLimiter::new(2);
        let g1 = limiter.acquire();
        let g2 = limiter.acquire();
        assert_eq!(limiter.current_in_flight(), 2);
        drop(g1);
        assert_eq!(limiter.current_in_flight(), 1);
        drop(g2);
        assert_eq!(limiter.current_in_flight(), 0);
    }

    #[test]
    fn test_loopback_keepalive_pool_reuse_and_accept_encoding() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::thread;
        use std::time::Duration;

        let client = match HttpClient::new() {
            Ok(c) => c,
            Err(_) => return, // Skip gracefully if libcurl.so.4 is unavailable
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let enc_headers = Arc::new(AtomicUsize::new(0));
        let accepts_srv = Arc::clone(&accepts);
        let enc_srv = Arc::clone(&enc_headers);

        let srv = thread::spawn(move || {
            let mut served = 0usize;
            while served < 50 {
                let (mut stream, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(_) => break,
                };
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_nodelay(true);
                let mut buf = [0u8; 4096];
                loop {
                    let n = match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    if String::from_utf8_lossy(&buf[..n])
                        .to_ascii_lowercase()
                        .contains("accept-encoding:")
                    {
                        enc_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    let body = br#"{"ok":true}"#;
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(hdr.as_bytes()).is_err() || stream.write_all(body).is_err() {
                        break;
                    }
                    served += 1;
                    if served >= 50 {
                        break;
                    }
                }
            }
        });

        let url = format!("http://{}/ping", addr);
        for _ in 0..50 {
            let resp = client.execute(&HttpRequest::get(&url)).unwrap();
            assert_eq!(resp.status, 200);
            assert_eq!(resp.as_str().unwrap(), r#"{"ok":true}"#);
            assert_eq!(resp.json().unwrap().get("ok").and_then(JsonValue::as_bool), Some(true));
        }
        let _ = srv.join();
        assert_eq!(accepts.load(Ordering::SeqCst), 1, "50 sequential requests must reuse 1 TCP connection");
        assert_eq!(enc_headers.load(Ordering::SeqCst), 50, "Accept-Encoding must be sent on every request");
        assert_eq!(client.pooled_handles(), 1);
    }
}
