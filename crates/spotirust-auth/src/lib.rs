//! Zero-dependency Spotify OAuth2 PKCE authentication, Client ID probing,
//! thread-safe single-flight token manager, and pure-`std` TV QR pairing server.
//!
//! Designed for LG webOS 3.5 (`rustc 1.63.0`, zero external crates).

use spotirust_core::config::AppConfig;
use spotirust_core::crypto::{base64url_encode, ct_eq, pkce_challenge, random_bytes};
use spotirust_core::error::{Error, Result};
use spotirust_core::http::{HttpRequest, HttpResponse, HttpTransport, QueryBuilder};
use spotirust_core::json::JsonValue;
use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SPOTIFY_AUTHORIZE_URL: &str = "https://accounts.spotify.com/authorize";
pub const SPOTIFY_TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
/// Spotify's official desktop playback client identity (used by librespot / Spotifast).
pub const PLAYBACK_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
pub const PLAYBACK_REDIRECT_URI: &str = "http://127.0.0.1:8898/login";
pub const PLAYBACK_SCOPES: &str = "streaming";
pub const DEFAULT_PAIRING_PORT: u16 = 8989;
pub const REDIRECT_PATH: &str = "/login";
pub const REFRESH_MARGIN_SECS: u64 = 60;
pub const REQUEST_LINE_LIMIT: usize = 8 * 1024;
pub const MAX_PAIRING_HEADERS: usize = 32;
pub const MAX_CONCURRENT_PAIRING_WORKERS: usize = 2;
pub const PAIRING_IO_TIMEOUT: Duration = Duration::from_secs(2);
pub const PAIRING_REQUEST_DEADLINE: Duration = Duration::from_secs(5);

/// Returns current UNIX epoch time in seconds.
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Checks whether `id` has the 32-hex-digit shape of a Spotify Client ID.
pub fn looks_like_client_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

// ============================================================================
// OAuthScopes
// ============================================================================

/// Complete set of Spotify OAuth2 scopes required by SpotiRust.
pub struct OAuthScopes;

impl OAuthScopes {
    pub const ALL: &'static [&'static str] = &[
        "user-read-private",
        "user-read-email",
        "user-library-read",
        "user-library-modify",
        "playlist-read-private",
        "playlist-read-collaborative",
        "user-read-playback-state",
        "user-modify-playback-state",
        "user-read-currently-playing",
        "user-read-recently-played",
        "user-top-read",
        "user-follow-read",
        "streaming",
    ];

    /// Spotify Web API + native `librespot` playback scopes for personal Spotify Developer apps.
    /// Includes `"streaming"` (required for `librespot` `Credentials::with_access_token` audio
    /// playback on TV) alongside full library, playlist, and playback-control scopes.
    pub const WEB_SCOPES: &'static [&'static str] = &[
        "streaming",
        "ugc-image-upload",
        "playlist-modify-private",
        "playlist-modify-public",
        "playlist-read-collaborative",
        "playlist-read-private",
        "user-follow-modify",
        "user-follow-read",
        "user-library-modify",
        "user-library-read",
        "user-modify-playback-state",
        "user-read-currently-playing",
        "user-read-playback-position",
        "user-read-playback-state",
        "user-read-private",
        "user-read-recently-played",
        "user-top-read",
    ];
    pub fn all() -> &'static [&'static str] {
        Self::ALL
    }

    pub fn as_scope_string() -> String {
        Self::ALL.join(" ")
    }

    pub fn contains_all(granted_scope: &str) -> bool {
        Self::ALL
            .iter()
            .all(|req| granted_scope.split_whitespace().any(|g| g == *req))
    }
}

// ============================================================================
// PkceSession
// ============================================================================

/// RFC 7636 PKCE (S256) authorization session with CSRF state.
#[derive(Clone, PartialEq, Eq)]
pub struct PkceSession {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl fmt::Debug for PkceSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkceSession")
            .field("verifier", &"<redacted>")
            .field("challenge", &self.challenge)
            .field("state", &"<redacted>")
            .finish()
    }
}

impl PkceSession {
    /// Generates a fresh 64-character PKCE verifier, S256 challenge, and 32-char CSRF state.
    pub fn generate() -> Self {
        let verifier = base64url_encode(&random_bytes(48));
        let challenge = pkce_challenge(&verifier);
        let state = base64url_encode(&random_bytes(24));
        Self {
            verifier,
            challenge,
            state,
        }
    }

    /// Reconstructs a PKCE session from a known verifier and state (useful for tests).
    pub fn from_parts(verifier: impl Into<String>, state: impl Into<String>) -> Self {
        let verifier = verifier.into();
        let challenge = pkce_challenge(&verifier);
        Self {
            verifier,
            challenge,
            state: state.into(),
        }
    }

    /// Builds the Spotify OAuth2 `/authorize` URL using custom `scopes`.
    pub fn authorize_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
        scopes: &[&str],
    ) -> String {
        let scope_str = scopes.join(" ");
        QueryBuilder::new()
            .param("client_id", client_id.trim())
            .param("response_type", "code")
            .param("redirect_uri", redirect_uri)
            .param("code_challenge_method", "S256")
            .param("code_challenge", &self.challenge)
            .param("state", &self.state)
            .param("scope", scope_str)
            .build_url(SPOTIFY_AUTHORIZE_URL)
    }

    /// Builds the Spotify OAuth2 `/authorize` URL with all [`OAuthScopes::ALL`] scopes.
    pub fn default_authorize_url(&self, client_id: &str, redirect_uri: &str) -> String {
        self.authorize_url(client_id, redirect_uri, OAuthScopes::all())
    }
}

// ============================================================================
// Client ID Probing (Spotifast pattern)
// ============================================================================

/// Result of probing Spotify's token endpoint with an intentionally invalid authorization code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientIdProbe {
    /// Spotify recognized the Client ID and rejected only the bogus code (`invalid_grant`).
    Valid,
    /// Spotify has never issued this Client ID (`invalid_client`).
    UnknownClientId,
    /// Spotify returned an unexpected response; fall back to full browser sign-in.
    Inconclusive,
}

/// Probes whether Spotify recognizes `client_id` before the user scans the QR code.
///
/// Never leaks raw token-endpoint response bodies in errors.
pub fn probe_client_id(transport: &dyn HttpTransport, client_id: &str) -> Result<ClientIdProbe> {
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err(Error::InvalidInput("Spotify Client ID is empty".into()));
    }
    let verifier = base64url_encode(&random_bytes(48));
    let redirect = format!("http://127.0.0.1:{}{REDIRECT_PATH}", DEFAULT_PAIRING_PORT);
    let req = HttpRequest::post_form(
        SPOTIFY_TOKEN_URL,
        &[
            ("client_id", cid),
            ("grant_type", "authorization_code"),
            ("code", "spotirust-client-check"),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier.as_str()),
        ],
    );
    let resp = transport.execute(&req)?;
    Ok(classify_client_id_probe(&resp))
}

fn classify_client_id_probe(resp: &HttpResponse) -> ClientIdProbe {
    if resp.status < 400 || resp.status >= 500 {
        return ClientIdProbe::Inconclusive;
    }
    let text = match resp.as_str() {
        Ok(t) => t,
        Err(_) => return ClientIdProbe::Inconclusive,
    };
    let json = match JsonValue::parse(text) {
        Ok(v) => v,
        Err(_) => return ClientIdProbe::Inconclusive,
    };
    match json.get("error").and_then(JsonValue::as_str) {
        Some("invalid_grant") => ClientIdProbe::Valid,
        Some("invalid_client") => ClientIdProbe::UnknownClientId,
        _ => ClientIdProbe::Inconclusive,
    }
}

// ============================================================================
// TokenSet, Exchange, Refresh
// ============================================================================

/// OAuth2 access + refresh token bundle with redacted `Debug` formatting.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct TokenSet {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_epoch: u64,
    pub scope: String,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("client_id", &self.client_id)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at_epoch", &self.expires_at_epoch)
            .field("scope", &self.scope)
            .finish()
    }
}

impl TokenSet {
    pub fn is_expired(&self, now_epoch: u64) -> bool {
        now_epoch >= self.expires_at_epoch
    }

    pub fn needs_refresh(&self, now_epoch: u64, margin_secs: u64) -> bool {
        now_epoch.saturating_add(margin_secs) >= self.expires_at_epoch
    }

    pub fn has_scopes(&self, required: &[&str]) -> bool {
        required
            .iter()
            .all(|s| self.scope.split_whitespace().any(|g| g == *s))
    }

    pub fn apply_to_config(&self, cfg: &mut AppConfig) {
        cfg.client_id = self.client_id.clone();
        cfg.access_token = Some(self.access_token.clone());
        cfg.refresh_token = Some(self.refresh_token.clone());
        cfg.token_expires_epoch = self.expires_at_epoch;
        cfg.oauth_scope = if self.scope.is_empty() {
            None
        } else {
            Some(self.scope.clone())
        };
    }

    pub fn from_config(cfg: &AppConfig) -> Option<Self> {
        let access_token = match &cfg.access_token {
            Some(t) if !t.is_empty() => t.clone(),
            _ => return None,
        };
        let refresh_token = match &cfg.refresh_token {
            Some(t) if !t.is_empty() => t.clone(),
            _ => return None,
        };
        if cfg.client_id.trim().is_empty() {
            return None;
        }
        Some(Self {
            client_id: cfg.client_id.clone(),
            access_token,
            refresh_token,
            expires_at_epoch: cfg.token_expires_epoch,
            scope: cfg.oauth_scope.clone().unwrap_or_default(),
        })
    }
}

/// Exchanges a PKCE authorization code for an initial [`TokenSet`].
pub fn exchange_code(
    transport: &dyn HttpTransport,
    client_id: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<TokenSet> {
    let cid = client_id.trim();
    if cid.is_empty() || code.trim().is_empty() || code_verifier.trim().is_empty() {
        return Err(Error::InvalidInput(
            "client_id, code, and code_verifier must be non-empty".into(),
        ));
    }
    let req = HttpRequest::post_form(
        SPOTIFY_TOKEN_URL,
        &[
            ("client_id", cid),
            ("grant_type", "authorization_code"),
            ("code", code.trim()),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier.trim()),
        ],
    );
    let resp = transport.execute(&req)?;
    parse_token_response(cid, &resp, None)
}

/// Refreshes an expired or expiring access token using `refresh_token`.
pub fn refresh_token(
    transport: &dyn HttpTransport,
    client_id: &str,
    refresh_tok: &str,
) -> Result<TokenSet> {
    let cid = client_id.trim();
    if cid.is_empty() || refresh_tok.trim().is_empty() {
        return Err(Error::SignInExpired);
    }
    let req = HttpRequest::post_form(
        SPOTIFY_TOKEN_URL,
        &[
            ("client_id", cid),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_tok.trim()),
        ],
    );
    let resp = transport.execute(&req)?;
    parse_token_response(cid, &resp, Some(refresh_tok.trim()))
}

/// Parses Spotify's token endpoint response while NEVER leaking raw response body
/// contents in returned errors (`token_errors_never_include_authorization_response_contents`).
fn parse_token_response(
    client_id: &str,
    resp: &HttpResponse,
    previous_refresh: Option<&str>,
) -> Result<TokenSet> {
    let text = resp.as_str().unwrap_or("");
    if resp.status == 429 {
        return Err(Error::RateLimited {
            retry_after_secs: resp.retry_after_secs().unwrap_or(5),
        });
    }
    if resp.status >= 400 && resp.status < 500 {
        let error_code = JsonValue::parse(text)
            .ok()
            .and_then(|v| v.get("error").and_then(JsonValue::as_str).map(String::from));
        return match error_code.as_deref() {
            Some("invalid_grant") => Err(Error::SignInExpired),
            Some("invalid_client") => Err(Error::Auth(
                "Invalid Spotify Client ID; check your app settings".into(),
            )),
            Some("invalid_scope") => Err(Error::Auth(
                "Spotify rejected the requested OAuth scopes".into(),
            )),
            Some("access_denied") => Err(Error::Auth("Spotify authorization was denied".into())),
            _ => {
                if resp.status == 401 {
                    Err(Error::SignInExpired)
                } else {
                    Err(Error::Auth(format!(
                        "Spotify token endpoint rejected request (HTTP {})",
                        resp.status
                    )))
                }
            }
        };
    }
    if resp.status < 200 || resp.status >= 300 {
        // Redact body so raw token endpoint responses are never surfaced in errors.
        return Err(Error::HttpStatus {
            status: resp.status,
            body: String::new(),
        });
    }
    let json = JsonValue::parse(text)
        .map_err(|_| Error::Decode("Spotify returned an unreadable token response".into()))?;
    let access_token = match json.get("access_token").and_then(JsonValue::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return Err(Error::Decode(
                "Spotify token response missing access_token".into(),
            ));
        }
    };
    let refresh_token = match json.get("refresh_token").and_then(JsonValue::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => match previous_refresh {
            Some(prev) if !prev.is_empty() => prev.to_string(),
            _ => {
                return Err(Error::Decode(
                    "Spotify token response missing refresh_token".into(),
                ));
            }
        },
    };
    let expires_in = json
        .get("expires_in")
        .and_then(JsonValue::as_u64)
        .unwrap_or(3600);
    let scope = json
        .get("scope")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();

    Ok(TokenSet {
        client_id: client_id.to_string(),
        access_token,
        refresh_token,
        expires_at_epoch: now_epoch_secs().saturating_add(expires_in),
        scope,
    })
}

// ============================================================================
// TokenManager (Non-blocking Single-Flight + Generation Counter)
// ============================================================================

/// Thread-safe single-flight OAuth2 token manager modeled after Spotifast's `WebTokens`.
///
/// - Uses a dedicated `refresh_lock` for single-flight HTTP refreshes while **never**
///   holding `state` across blocking network I/O, so `sign_out()` is always instant.
/// - Re-checks `generation` after the HTTP refresh completes before storing the new token.
pub struct TokenManager {
    state: Mutex<Option<TokenSet>>,
    refresh_lock: Mutex<()>,
    generation: AtomicU64,
    refresh_margin_secs: u64,
}

impl TokenManager {
    pub fn new(initial: Option<TokenSet>) -> Self {
        Self {
            state: Mutex::new(initial),
            refresh_lock: Mutex::new(()),
            generation: AtomicU64::new(1),
            refresh_margin_secs: REFRESH_MARGIN_SECS,
        }
    }

    pub fn with_refresh_margin(mut self, margin_secs: u64) -> Self {
        self.refresh_margin_secs = margin_secs;
        self
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn is_signed_in(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.is_some()
    }

    pub fn current_token(&self) -> Option<TokenSet> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }

    /// Installs a new [`TokenSet`] and increments the generation counter.
    pub fn set_token(&self, token: TokenSet) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let new_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *guard = Some(token);
        new_gen
    }

    /// Clears stored credentials and increments the generation counter immediately
    /// without waiting on any in-flight HTTP refresh.
    pub fn sign_out(&self) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let new_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *guard = None;
        new_gen
    }

    /// Returns a valid `(access_token, generation)` pair, proactively refreshing
    /// when within `refresh_margin_secs` of expiry.
    pub fn ensure_valid_token(&self, transport: &dyn HttpTransport) -> Result<(String, u64)> {
        self.resolve_token(transport, None, None)
    }

    /// Handles an HTTP 401 response for `rejected_token` issued under `expected_generation`.
    pub fn refresh_on_unauthorized(
        &self,
        transport: &dyn HttpTransport,
        rejected_token: &str,
        expected_generation: u64,
    ) -> Result<(String, u64)> {
        self.resolve_token(transport, Some(rejected_token), Some(expected_generation))
    }

    fn resolve_token(
        &self,
        transport: &dyn HttpTransport,
        rejected: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(String, u64)> {
        // Fast path: check under state lock without blocking
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let current_gen = self.generation.load(Ordering::SeqCst);
            if let Some(exp) = expected_generation {
                if current_gen != exp {
                    return Err(Error::SignInExpired);
                }
            }
            let token = match guard.as_ref() {
                Some(t) => t,
                None => return Err(Error::SignInExpired),
            };
            let now = now_epoch_secs();
            let force_refresh = match rejected {
                Some(bad) => bad == token.access_token.as_str(),
                None => false,
            };
            if !force_refresh && !token.needs_refresh(now, self.refresh_margin_secs) {
                return Ok((token.access_token.clone(), current_gen));
            }
        }

        // Single-flight refresh lock (state lock is NOT held across HTTP I/O)
        let _refresh_guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());

        // Re-check under state lock in case another thread already refreshed or signed out
        let (snapshot, start_gen, force_refresh) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let current_gen = self.generation.load(Ordering::SeqCst);
            if let Some(exp) = expected_generation {
                if current_gen != exp {
                    return Err(Error::SignInExpired);
                }
            }
            let token = match guard.as_ref() {
                Some(t) => t.clone(),
                None => return Err(Error::SignInExpired),
            };
            let now = now_epoch_secs();
            let force = match rejected {
                Some(bad) => bad == token.access_token.as_str(),
                None => false,
            };
            if !force && !token.needs_refresh(now, self.refresh_margin_secs) {
                return Ok((token.access_token, current_gen));
            }
            (token, current_gen, force)
        };

        // Perform blocking HTTP refresh WITHOUT holding `self.state`
        let refresh_res = refresh_token(transport, &snapshot.client_id, &snapshot.refresh_token);

        match refresh_res {
            Ok(mut updated) => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                // Discard if sign_out() or set_token() occurred while HTTP was in flight
                if self.generation.load(Ordering::SeqCst) != start_gen || guard.is_none() {
                    return Err(Error::SignInExpired);
                }
                if updated.scope.is_empty() && !snapshot.scope.is_empty() {
                    updated.scope = snapshot.scope;
                }
                let access = updated.access_token.clone();
                *guard = Some(updated);
                Ok((access, start_gen))
            }
            Err(Error::SignInExpired) => Err(Error::SignInExpired),
            Err(Error::Auth(msg)) => Err(Error::Auth(msg)),
            Err(err) => {
                let now = now_epoch_secs();
                if self.generation.load(Ordering::SeqCst) != start_gen {
                    return Err(Error::SignInExpired);
                }
                if !force_refresh && !snapshot.is_expired(now) {
                    Ok((snapshot.access_token, start_gen))
                } else {
                    Err(err)
                }
            }
        }
    }
}

// ============================================================================
// TvPairingServer (Bounded HTTP Server for QR Phone Pairing)
// ============================================================================

/// Distinguishes personal Web API pairing from Spotify desktop Playback (librespot) pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingGrantKind {
    WebApi,
    Playback,
}

/// Authorization callback payload delivered from the phone browser to the TV app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingResult {
    pub kind: PairingGrantKind,
    pub code: String,
    pub state: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub code_verifier: String,
}

/// Callback returning current runtime/error log text for the local TV diagnostics web UI.
pub type LogProvider = Arc<dyn Fn() -> String + Send + Sync>;

struct PairingSharedState {
    pkce: PkceSession,
    playback_pkce: PkceSession,
    client_id: String,
    redirect_uri: String,
    port: u16,
    log_provider: Option<LogProvider>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

fn notify_pairing_waker(shared: &Arc<Mutex<PairingSharedState>>) {
    let waker = {
        let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.waker.as_ref().map(Arc::clone)
    };
    if let Some(cb) = waker {
        cb();
    }
}

struct WorkerGuard(Arc<AtomicUsize>);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Pure-`std` HTTP server on `0.0.0.0:<port>` enabling phone-based Spotify PKCE pairing via TV QR code.
///
/// Hardened against DoS and header injection:
/// - Caps request line + headers at `8192` bytes and `32` header lines
/// - Dispatches connections to bounded workers (max `2` concurrent) with `2s` I/O timeouts
/// - Sanitizes `Host` headers and strips/rejects `\r`/`\n` in `Location` redirects
/// - Locks `client_id` once an active pairing flow begins
pub struct TvPairingServer {
    port: u16,
    shared: Arc<Mutex<PairingSharedState>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TvPairingServer {
    /// Binds to `0.0.0.0:port` (pass `0` for an OS-assigned ephemeral port in tests)
    /// and starts serving pairing requests in a background thread.
    pub fn start(
        port: u16,
        initial_client_id: Option<&str>,
    ) -> Result<(Self, mpsc::Receiver<PairingResult>)> {
        let addr: SocketAddr = ([0, 0, 0, 0], port).into();
        let listener = TcpListener::bind(addr).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                Error::Io(format!(
                    "Cannot start Spotify sign-in: port {} is already in use by another app",
                    port
                ))
            } else {
                Error::Io(e.to_string())
            }
        })?;
        let actual_port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let pkce = PkceSession::generate();
        let playback_pkce = PkceSession::generate();
        let shared = Arc::new(Mutex::new(PairingSharedState {
            pkce,
            playback_pkce,
            client_id: initial_client_id.unwrap_or("").trim().to_string(),
            redirect_uri: format!("http://127.0.0.1:{}{REDIRECT_PATH}", actual_port),
            port: actual_port,
            log_provider: None,
            waker: None,
        }));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();

        let thread_shared = Arc::clone(&shared);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            run_pairing_loop(listener, thread_shared, thread_shutdown, tx);
        });

        Ok((
            Self {
                port: actual_port,
                shared,
                shutdown,
                handle: Some(handle),
            },
            rx,
        ))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Attaches a live log provider rendered on `GET /` and served raw at `GET /logs`.
    pub fn set_log_provider(&self, provider: LogProvider) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.log_provider = Some(provider);
    }

    /// Registers a wake callback invoked immediately whenever a `PairingResult` is delivered,
    /// eliminating up to 5-second idle-poll stalls on `ScreenId::Login` after QR pairing.
    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.waker = Some(waker);
    }

    pub fn pkce(&self) -> PkceSession {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pkce
            .clone()
    }

    pub fn playback_pkce(&self) -> PkceSession {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .playback_pkce
            .clone()
    }

    pub fn pairing_url(&self, local_ip: &str) -> String {
        let raw_host = format!("{}:{}", local_ip.trim(), self.port);
        let host = sanitize_host_header(Some(&raw_host), self.port);
        format!("http://{}/", host)
    }

    pub fn callback_url(&self, _local_ip: &str) -> String {
        format!("http://127.0.0.1:{}{REDIRECT_PATH}", self.port)
    }

    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for TvPairingServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
fn poll_listener_readable(listener: &TcpListener, timeout_ms: i32) -> bool {
    use std::os::raw::c_int;
    use std::os::unix::io::AsRawFd;

    const POLLIN: i16 = 0x0001;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
    }

    loop {
        let mut pfd = PollFd {
            fd: listener.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let rc = unsafe { poll(&mut pfd as *mut PollFd, 1, timeout_ms) };
        if rc >= 0 {
            return rc > 0;
        }
        // EINTR = 4 on Linux/webOS: retry immediately; on persistent errors (EBADF/ENOMEM),
        // back off 20ms so we never busy-spin at 100% CPU.
        if std::io::Error::last_os_error().raw_os_error() == Some(4) {
            continue;
        }
        thread::sleep(Duration::from_millis(20));
        return false;
    }
}

#[cfg(not(unix))]
fn poll_listener_readable(_listener: &TcpListener, timeout_ms: i32) -> bool {
    let ms = (timeout_ms.max(1) as u64).min(15);
    thread::sleep(Duration::from_millis(ms));
    false
}

fn run_pairing_loop(
    listener: TcpListener,
    shared: Arc<Mutex<PairingSharedState>>,
    shutdown: Arc<AtomicBool>,
    tx: mpsc::Sender<PairingResult>,
) {
    let active_workers = Arc::new(AtomicUsize::new(0));
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                let current = active_workers.load(Ordering::SeqCst);
                if current >= MAX_CONCURRENT_PAIRING_WORKERS {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_write_timeout(Some(PAIRING_IO_TIMEOUT));
                    let _ = write_http_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "text/plain; charset=utf-8",
                        None,
                        "Pairing server busy",
                    );
                    continue;
                }
                active_workers.fetch_add(1, Ordering::SeqCst);
                let workers_ref = Arc::clone(&active_workers);
                let shared_ref = Arc::clone(&shared);
                let tx_ref = tx.clone();
                thread::spawn(move || {
                    let _guard = WorkerGuard(workers_ref);
                    let _ = handle_pairing_connection(stream, &shared_ref, &tx_ref);
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let _ = poll_listener_readable(&listener, 50);
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Validates a `Host` header: rejects `\r`, `\n`, whitespace, or any character outside
/// `[A-Za-z0-9.\-:\[\]]`.
pub fn sanitize_host_header(raw: Option<&str>, fallback_port: u16) -> String {
    if let Some(h) = raw {
        let trimmed = h.trim();
        let valid = !trimmed.is_empty()
            && trimmed.len() <= 253
            && trimmed.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
            });
        if valid {
            return trimmed.to_string();
        }
    }
    format!("127.0.0.1:{}", fallback_port)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos + 4);
    }
    if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        return Some(pos + 2);
    }
    None
}

fn handle_pairing_connection(
    mut stream: TcpStream,
    shared: &Arc<Mutex<PairingSharedState>>,
    tx: &mpsc::Sender<PairingResult>,
) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(PAIRING_IO_TIMEOUT));

    // Bound total request head (request line + headers) to REQUEST_LINE_LIMIT (8192 bytes)
    // and enforce an overall request deadline against Slowloris attacks.
    let deadline = Instant::now() + PAIRING_REQUEST_DEADLINE;
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        if let Some(end) = find_header_end(&buf) {
            break end;
        }
        if buf.len() >= REQUEST_LINE_LIMIT {
            let has_newline = buf[..REQUEST_LINE_LIMIT].contains(&b'\n');
            let (status, msg) = if !has_newline {
                ("414 URI Too Long", "Request line exceeds 8192 bytes")
            } else {
                (
                    "431 Request Header Fields Too Large",
                    "Request headers exceed 8192 bytes",
                )
            };
            return write_http_response(
                &mut stream,
                status,
                "text/plain; charset=utf-8",
                None,
                msg,
            );
        }
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(r) if !r.is_zero() => r,
            _ => {
                return write_http_response(
                    &mut stream,
                    "408 Request Timeout",
                    "text/plain; charset=utf-8",
                    None,
                    "Request timed out",
                );
            }
        };
        let _ = stream.set_read_timeout(Some(remaining.min(PAIRING_IO_TIMEOUT)));
        let max_read = (REQUEST_LINE_LIMIT - buf.len()).min(tmp.len());
        match stream.read(&mut tmp[..max_read]) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(());
                }
                break buf.len();
            }
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(ref e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return write_http_response(
                    &mut stream,
                    "408 Request Timeout",
                    "text/plain; charset=utf-8",
                    None,
                    "Request timed out",
                );
            }
            Err(e) => return Err(e),
        }
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.lines();
    let request_line = match lines.next() {
        Some(l) if !l.is_empty() => l,
        _ => return Ok(()),
    };
    let mut header_count: usize = 0;
    for line in lines {
        if line.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_PAIRING_HEADERS {
            return write_http_response(
                &mut stream,
                "431 Request Header Fields Too Large",
                "text/plain; charset=utf-8",
                None,
                "Too many request headers",
            );
        }
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method != "GET" {
        return write_http_response(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            None,
            "Method Not Allowed",
        );
    }

    let (path, query) = match target.find('?') {
        Some(idx) => (&target[..idx], &target[idx + 1..]),
        None => (target, ""),
    };

    match path {
        "/" => {
            let (prefill_cid, port, pkce_state, playback_state, provider) = {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    guard.client_id.clone(),
                    guard.port,
                    guard.pkce.state.clone(),
                    guard.playback_pkce.state.clone(),
                    guard.log_provider.clone(),
                )
            };
            let logs_raw = provider.map(|f| f()).unwrap_or_default();
            let logs_text = if logs_raw.trim().is_empty() {
                "Логи пока пусты.".to_string()
            } else {
                logs_raw
            };
            let callback_hint = format!("http://127.0.0.1:{}{REDIRECT_PATH}", port);
            let html = render_pairing_page(
                &prefill_cid,
                &callback_hint,
                &pkce_state,
                &playback_state,
                &logs_text,
            );
            write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                None,
                &html,
            )
        }
        "/logs" => {
            let provider = {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                guard.log_provider.clone()
            };
            let logs_raw = provider.map(|f| f()).unwrap_or_default();
            let body = if logs_raw.trim().is_empty() {
                "Логи пока пусты.".to_string()
            } else {
                logs_raw
            };
            write_http_response(
                &mut stream,
                "200 OK",
                "text/plain; charset=utf-8",
                None,
                &body,
            )
        }
        "/start-playback" => {
            let auth_url = {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                let base = guard.playback_pkce.authorize_url(
                    PLAYBACK_CLIENT_ID,
                    PLAYBACK_REDIRECT_URI,
                    &[PLAYBACK_SCOPES],
                );
                format!("{}&show_dialog=true", base)
            };
            if auth_url.contains('\r') || auth_url.contains('\n') {
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    None,
                    "Invalid redirect URL",
                );
            }
            write_http_response(
                &mut stream,
                "302 Found",
                "text/plain; charset=utf-8",
                Some(&auth_url),
                "Redirecting to Spotify Playback...",
            )
        }
        "/complete-playback" => {
            let params = parse_query_params(query);
            let raw_input = params
                .iter()
                .find(|(k, _)| k == "callback_url")
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            let form_state = params
                .iter()
                .find(|(k, _)| k == "playback_state" || k == "state")
                .map(|(_, v)| v.trim().to_string())
                .filter(|s| !s.is_empty());
            let without_fragment = match raw_input.find('#') {
                Some(idx) => &raw_input[..idx],
                None => raw_input.as_str(),
            };
            let is_url_or_query = without_fragment.contains('?')
                || without_fragment.contains('=')
                || without_fragment.contains("://");
            let extracted_query = match without_fragment.find('?') {
                Some(idx) => &without_fragment[idx + 1..],
                None => without_fragment,
            };
            let parsed = parse_query_params(extracted_query);
            let mut code: Option<String> = None;
            let mut url_state: Option<String> = None;
            let mut oauth_error: Option<String> = None;
            for (k, v) in parsed {
                match k.as_str() {
                    "code" => code = Some(v),
                    "state" => url_state = Some(v),
                    "error" => oauth_error = Some(v),
                    _ => {}
                }
            }
            if code.is_none() && !without_fragment.is_empty() && !is_url_or_query {
                code = Some(without_fragment.to_string());
            }
            if let Some(err) = oauth_error {
                let html = render_error_page(&format!(
                    "Spotify отклонил активацию звука: {}",
                    html_escape(&err)
                ));
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    None,
                    &html,
                );
            }
            let (expected_state, verifier) = {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    guard.playback_pkce.state.clone(),
                    guard.playback_pkce.verifier.clone(),
                )
            };
            let form_state_valid = match form_state.as_deref() {
                Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                None => true,
            };
            let state_ok = if !form_state_valid {
                false
            } else if is_url_or_query {
                match url_state.as_deref() {
                    Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                    None => match form_state.as_deref() {
                        Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                        None => false,
                    },
                }
            } else {
                match form_state.as_deref() {
                    Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                    None => false,
                }
            };
            if !state_ok {
                let html = render_error_page(
                    "Ошибка проверки безопасности (CSRF state mismatch). Откройте вход для звука заново.",
                );
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    None,
                    &html,
                );
            }
            let auth_code = match code {
                Some(c) if !c.is_empty() => c,
                _ => {
                    let html = render_error_page(
                        "Не найден параметр code=. Вставьте полную ссылку из адресной строки (http://127.0.0.1:8898/login?code=...).",
                    );
                    return write_http_response(
                        &mut stream,
                        "400 Bad Request",
                        "text/html; charset=utf-8",
                        None,
                        &html,
                    );
                }
            };
            {
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                guard.playback_pkce = PkceSession::generate();
            }
            let _ = tx.send(PairingResult {
                kind: PairingGrantKind::Playback,
                code: auth_code,
                state: expected_state,
                client_id: PLAYBACK_CLIENT_ID.to_string(),
                redirect_uri: PLAYBACK_REDIRECT_URI.to_string(),
                code_verifier: verifier,
            });
            notify_pairing_waker(&shared);
            let html = render_success_page();
            write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                None,
                &html,
            )
        }
        "/start" => {
            let params = parse_query_params(query);
            let submitted_cid = params
                .iter()
                .find(|(k, _)| k == "client_id")
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            if submitted_cid.is_empty() {
                let html = render_error_page("Введите Spotify Client ID перед продолжением.");
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    None,
                    &html,
                );
            }
            if !looks_like_client_id(&submitted_cid) {
                let html = render_error_page(
                    "Некорректный Client ID: требуется 32 шестнадцатеричных символа (0-9, a-f).",
                );
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    None,
                    &html,
                );
            }
            let submitted_redirect_uri = params
                .iter()
                .find(|(k, _)| k == "redirect_uri")
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            let auth_url = {
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                // Do not let an arbitrary /start request overwrite an already-bound Client ID or redirect_uri
                let default_redirect = format!("http://127.0.0.1:{}{REDIRECT_PATH}", guard.port);
                let candidate_redirect = if !submitted_redirect_uri.is_empty()
                    && (submitted_redirect_uri
                        .strip_prefix("http://")
                        .map_or(false, |s| s.starts_with("127.0.0.1") || s.starts_with("[::1]"))
                        || submitted_redirect_uri.starts_with("https://"))
                {
                    submitted_redirect_uri
                } else {
                    default_redirect
                };
                let redirect_uri = if !guard.client_id.is_empty() {
                    if guard.client_id != submitted_cid {
                        let html = render_error_page(
                            "Сессия входа уже привязана к другому Client ID. Перезапустите вход на ТВ.",
                        );
                        return write_http_response(
                            &mut stream,
                            "409 Conflict",
                            "text/html; charset=utf-8",
                            None,
                            &html,
                        );
                    }
                    if candidate_redirect != guard.redirect_uri {
                        let html = render_error_page(
                            "Сессия входа уже привязана к другому Redirect URI. Перезапустите вход на ТВ.",
                        );
                        return write_http_response(
                            &mut stream,
                            "409 Conflict",
                            "text/html; charset=utf-8",
                            None,
                            &html,
                        );
                    }
                    guard.redirect_uri.clone()
                } else {
                    guard.client_id = submitted_cid.clone();
                    guard.redirect_uri = candidate_redirect.clone();
                    candidate_redirect
                };
                guard
                    .pkce
                    .authorize_url(&submitted_cid, &redirect_uri, OAuthScopes::WEB_SCOPES)
            };
            if auth_url.contains('\r') || auth_url.contains('\n') {
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    None,
                    "Invalid redirect URL",
                );
            }
            write_http_response(
                &mut stream,
                "302 Found",
                "text/plain; charset=utf-8",
                Some(&auth_url),
                "Redirecting to Spotify...",
            )
        }
        "/complete" => {
            let params = parse_query_params(query);
            let raw_input = params
                .iter()
                .find(|(k, _)| k == "callback_url")
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            let form_state = params
                .iter()
                .find(|(k, _)| k == "state")
                .map(|(_, v)| v.trim().to_string())
                .filter(|s| !s.is_empty());
            // Strip any URL #fragment before parsing query parameters
            let without_fragment = match raw_input.find('#') {
                Some(idx) => &raw_input[..idx],
                None => raw_input.as_str(),
            };
            let is_url_or_query = without_fragment.contains('?')
                || without_fragment.contains('=')
                || without_fragment.contains("://");
            let extracted_query = match without_fragment.find('?') {
                Some(idx) => &without_fragment[idx + 1..],
                None => without_fragment,
            };
            let parsed = parse_query_params(extracted_query);
            let mut code: Option<String> = None;
            let mut url_state: Option<String> = None;
            let mut oauth_error: Option<String> = None;
            for (k, v) in parsed {
                match k.as_str() {
                    "code" => code = Some(v),
                    "state" => url_state = Some(v),
                    "error" => oauth_error = Some(v),
                    _ => {}
                }
            }
            if code.is_none() && !without_fragment.is_empty() && !is_url_or_query {
                code = Some(without_fragment.to_string());
            }
            if let Some(err) = oauth_error {
                let html = render_error_page(&format!("Spotify отклонил вход: {}", html_escape(&err)));
                return write_http_response(&mut stream, "400 Bad Request", "text/html; charset=utf-8", None, &html);
            }
            let (expected_state, client_id, redirect_uri, verifier) = {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    guard.pkce.state.clone(),
                    guard.client_id.clone(),
                    guard.redirect_uri.clone(),
                    guard.pkce.verifier.clone(),
                )
            };
            if client_id.is_empty() {
                let html = render_error_page("Сначала нажмите «1. Войти через Spotify» с вашим Client ID.");
                return write_http_response(&mut stream, "400 Bad Request", "text/html; charset=utf-8", None, &html);
            }
            let form_state_valid = match form_state.as_deref() {
                Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                None => true,
            };
            let state_ok = if !form_state_valid {
                false
            } else if is_url_or_query {
                match url_state.as_deref() {
                    Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                    None => false,
                }
            } else {
                match form_state.as_deref() {
                    Some(s) => ct_eq(s.as_bytes(), expected_state.as_bytes()),
                    None => false,
                }
            };
            if !state_ok {
                let html = render_error_page("Ошибка проверки безопасности (CSRF state mismatch). Начните вход заново.");
                return write_http_response(&mut stream, "400 Bad Request", "text/html; charset=utf-8", None, &html);
            }
            let auth_code = match code {
                Some(c) if !c.is_empty() => c,
                _ => {
                    let html = render_error_page("Не найден параметр code=. Вставьте полную ссылку из адресной строки.");
                    return write_http_response(&mut stream, "400 Bad Request", "text/html; charset=utf-8", None, &html);
                }
            };
            let _ = tx.send(PairingResult {
                kind: PairingGrantKind::WebApi,
                code: auth_code,
                state: expected_state,
                client_id,
                redirect_uri,
                code_verifier: verifier,
            });
            notify_pairing_waker(&shared);
            let html = render_success_page();
            write_http_response(&mut stream, "200 OK", "text/html; charset=utf-8", None, &html)
        }
        "/login" | "/callback" => {
            let params = parse_query_params(query);
            let mut code: Option<String> = None;
            let mut state: Option<String> = None;
            let mut oauth_error: Option<String> = None;
            for (k, v) in params {
                match k.as_str() {
                    "code" => code = Some(v),
                    "state" => state = Some(v),
                    "error" => oauth_error = Some(v),
                    _ => {}
                }
            }
            if let Some(err) = oauth_error {
                let html =
                    render_error_page(&format!("Spotify отклонил вход: {}", html_escape(&err)));
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    None,
                    &html,
                );
            }
            let (expected_state, client_id, redirect_uri, verifier) = {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    guard.pkce.state.clone(),
                    guard.client_id.clone(),
                    guard.redirect_uri.clone(),
                    guard.pkce.verifier.clone(),
                )
            };
            if client_id.is_empty() {
                let html = render_error_page(
                    "Сначала нажмите «1. Войти через Spotify» с вашим Client ID.",
                );
                return write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    None,
                    &html,
                );
            }
            match state.as_deref() {
                Some(s) if ct_eq(s.as_bytes(), expected_state.as_bytes()) => {}
                _ => {
                    let html = render_error_page(
                        "Ошибка проверки безопасности (CSRF state mismatch). Попробуйте снова.",
                    );
                    return write_http_response(
                        &mut stream,
                        "400 Bad Request",
                        "text/html; charset=utf-8",
                        None,
                        &html,
                    );
                }
            }
            let auth_code = match code {
                Some(c) if !c.is_empty() => c,
                _ => {
                    let html = render_error_page("Spotify не вернул код авторизации.");
                    return write_http_response(
                        &mut stream,
                        "400 Bad Request",
                        "text/html; charset=utf-8",
                        None,
                        &html,
                    );
                }
            };
            let _ = tx.send(PairingResult {
                kind: PairingGrantKind::WebApi,
                code: auth_code,
                state: expected_state,
                client_id,
                redirect_uri,
                code_verifier: verifier,
            });
            notify_pairing_waker(&shared);
            let html = render_success_page();
            write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                None,
                &html,
            )
        }
        _ => write_http_response(
            &mut stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            None,
            "Not Found",
        ),
    }
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    location: Option<&str>,
    body: &str,
) -> std::io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n",
        status,
        content_type,
        body.len()
    );
    if let Some(loc) = location {
        let safe_loc: String = loc.chars().filter(|&c| c != '\r' && c != '\n').collect();
        header.push_str(&format!("Location: {}\r\n", safe_loc));
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

/// Decodes `application/x-www-form-urlencoded` query strings into `(key, value)` pairs.
pub fn parse_query_params(query: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.find('=') {
            Some(idx) => (&pair[..idx], &pair[idx + 1..]),
            None => (pair, ""),
        };
        out.push((url_decode(k), url_decode(v)));
    }
    out
}

/// Percent-decodes a URL query component (treating `+` as space).
pub fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn render_pairing_page(
    prefill_client_id: &str,
    callback_hint: &str,
    csrf_state: &str,
    playback_csrf_state: &str,
    initial_logs: &str,
) -> String {
    let escaped_cid = html_escape(prefill_client_id);
    let escaped_cb = html_escape(callback_hint);
    let escaped_state = html_escape(csrf_state);
    let escaped_pb_state = html_escape(playback_csrf_state);
    let escaped_logs = html_escape(initial_logs);
    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SpotiRust TV — Вход через Spotify</title>
<style>
body{{margin:0;background:#121212;color:#fff;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;display:flex;flex-direction:column;align-items:center;justify-content:flex-start;min-height:100vh;padding:20px;box-sizing:border-box;gap:18px}}
.card{{background:#181818;border-radius:16px;padding:28px;max-width:560px;width:100%;box-sizing:border-box;box-shadow:0 12px 32px rgba(0,0,0,.6)}}
.card-accent{{border:1px solid rgba(29,185,84,.45)}}
h1{{margin:0 0 8px;font-size:24px;color:#1DB954}}
h2{{margin:0 0 10px;font-size:17px;color:#E6E8EE}}
p{{color:#B3B3B3;font-size:14px;line-height:1.5;margin:0 0 16px}}
label{{display:block;font-size:13px;color:#E0E0E0;margin-bottom:6px;font-weight:600}}
input{{width:100%;padding:12px 14px;border-radius:8px;border:1px solid #333;background:#242424;color:#fff;font-size:15px;box-sizing:border-box;margin-bottom:16px}}
button,.btn-link{{display:block;width:100%;padding:14px;border:none;border-radius:999px;background:#1DB954;color:#000;font-weight:700;font-size:16px;cursor:pointer;text-align:center;text-decoration:none;box-sizing:border-box}}
.btn-link:hover,button:hover{{filter:brightness(1.06)}}
.hint{{font-size:12px;color:#888;margin-top:16px;word-break:break-all}}
code{{color:#1DB954}}
.logs-header{{display:flex;align-items:center;justify-content:space-between;gap:10px;margin-bottom:10px;flex-wrap:wrap}}
.logs-actions{{display:flex;gap:8px}}
.btn-sm{{width:auto;padding:7px 14px;border-radius:8px;background:#24262E;color:#E6E8EE;border:1px solid #3A3D4A;font-size:13px;font-weight:600;cursor:pointer}}
.btn-sm:hover{{background:#2F323E}}
#tv-logs{{margin:0;padding:14px;max-height:360px;overflow:auto;background:#0D0E12;color:#D6DCE8;border:1px solid #262934;border-radius:10px;font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:12px;line-height:1.45;white-space:pre-wrap;word-break:break-word}}
</style>
</head>
<body>
<div class="card card-accent">
<h1>Аудио на ТВ (Spotify Connect / Нативный звук)</h1>
<p>1 клик, свой Client ID не нужен. Выполняется один раз — далее сохраняется навсегда.</p>
<a class="btn-link" href="/start-playback" target="_blank">1. Открыть вход для звука на ТВ</a>
<hr style="border:none;border-top:1px solid #333;margin:20px 0">
<p>После входа браузер перейдёт на <code>http://127.0.0.1:8898/login?code=...</code> (страница не откроется — это нормально). Скопируйте ссылку из адресной строки и вставьте сюда:</p>
<form action="/complete-playback" method="GET">
<input type="hidden" name="playback_state" value="{4}">
<label for="pb_callback_url">Ссылка из адресной строки (порт 8898)</label>
<input id="pb_callback_url" name="callback_url" type="text" placeholder="http://127.0.0.1:8898/login?code=..." required autocomplete="off">
<button type="submit">2. Активировать звук на ТВ</button>
</form>
</div>
<div class="card">
<h2>SpotiRust TV — Вход в библиотеку (Web API)</h2>
<p>1. Укажите в Spotify Dashboard Redirect URI: <code>{1}</code>, введите Client ID и откройте вход.</p>
<form action="/start" method="GET" target="_blank">
<label for="client_id">Spotify Client ID</label>
<input id="client_id" name="client_id" type="text" value="{0}" placeholder="32-символьный Client ID" required autocomplete="off">
<label for="redirect_uri">Redirect URI</label><div style="display:flex;gap:8px;margin-bottom:14px"><input id="redirect_uri" name="redirect_uri" type="text" value="{1}" style="flex:1;margin-bottom:0" /><button type="button" class="btn-sm" style="padding:10px 14px" onclick="copyText(document.getElementById('redirect_uri').value, this)">Копировать</button></div><button type="submit">1. Войти через Spotify</button>
</form>
<hr style="border:none;border-top:1px solid #333;margin:20px 0">
<p>2. После входа Spotify перенаправит на <code>127.0.0.1</code> (страница не откроется — это нормально). Скопируйте ссылку из адресной строки и вставьте сюда:</p>
<form action="/complete" method="GET">
<input type="hidden" name="state" value="{2}">
<label for="callback_url">Ссылка из адресной строки</label>
<input id="callback_url" name="callback_url" type="text" placeholder="Вставьте ссылку после входа (?code=...)" required autocomplete="off">
<button type="submit">2. Завершить вход на ТВ</button>
</form>
<div class="hint">Redirect URI для Spotify Dashboard:<br><code>{1}</code></div>
</div>
<div class="card">
<div class="logs-header">
<h2>Логи ошибок и работы ТВ</h2>
<div class="logs-actions">
<button type="button" class="btn-sm" onclick="refreshTvLogs(true)">Обновить</button>
<button type="button" class="btn-sm" onclick="copyText(document.getElementById('tv-logs').textContent, this)">Копировать</button>
</div>
</div>
<pre id="tv-logs">{3}</pre>
</div>
<script>
function copyText(text, btn) {{
  function markCopied() {{
    if (!btn) return;
    var orig = btn.getAttribute('data-orig') || btn.textContent;
    btn.setAttribute('data-orig', orig);
    btn.textContent = 'Скопировано ✓';
    setTimeout(function() {{ btn.textContent = orig; }}, 2000);
  }}
  function fallbackCopy() {{
    var ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.top = '-9999px';
    ta.style.left = '-9999px';
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    try {{ ta.setSelectionRange(0, 999999); }} catch (e) {{}}
    try {{ document.execCommand('copy'); markCopied(); }} catch (e) {{}}
    document.body.removeChild(ta);
  }}
  if (navigator.clipboard && window.isSecureContext) {{
    navigator.clipboard.writeText(text).then(markCopied).catch(fallbackCopy);
  }} else {{
    fallbackCopy();
  }}
}}
function refreshTvLogs(forceScroll) {{
  var el = document.getElementById('tv-logs');
  if (!el) return;
  var atBottom = forceScroll || (el.scrollHeight - el.scrollTop - el.clientHeight < 24);
  fetch('/logs', {{ cache: 'no-store' }}).then(function(r) {{
    return r.ok ? r.text() : null;
  }}).then(function(t) {{
    if (t !== null) {{
      el.textContent = t;
      if (atBottom) el.scrollTop = el.scrollHeight;
    }}
  }}).catch(function() {{}});
}}
setInterval(function() {{ refreshTvLogs(false); }}, 3000);
</script>
</body>
</html>"#,
        escaped_cid, escaped_cb, escaped_state, escaped_logs, escaped_pb_state
    )
}

fn render_success_page() -> String {
    r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SpotiRust TV — Подключено</title>
<style>
body{margin:0;background:#121212;color:#fff;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;padding:20px;box-sizing:border-box}
.card{background:#181818;border-radius:16px;padding:28px;max-width:420px;width:100%;text-align:center}
h1{color:#1DB954;margin:0 0 12px}
p{color:#B3B3B3;margin:0;line-height:1.5}
</style>
</head>
<body>
<div class="card">
<h1>Подключено!</h1>
<p>Авторизация передана на телевизор LG webOS. Можно закрыть эту вкладку.</p>
<p style="margin-top:16px"><a href="/" style="color:#1DB954;text-decoration:none;font-size:14px">Вернуться на страницу настройки и логов</a></p>
</div>
</body>
</html>"#
        .to_string()
}

fn render_error_page(message: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SpotiRust TV — Ошибка</title>
<style>
body{{margin:0;background:#121212;color:#fff;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;padding:20px;box-sizing:border-box}}
.card{{background:#181818;border-radius:16px;padding:28px;max-width:420px;width:100%;text-align:center}}
h1{{color:#E91429;margin:0 0 12px}}
p{{color:#B3B3B3;margin:0;line-height:1.5}}
</style>
</head>
<body>
<div class="card">
<h1>Ошибка входа</h1>
<p>{}</p>
</div>
</body>
</html>"#,
        message
    )
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_core::http::MockHttpClient;
    use spotirust_core::qr::QrCode;
    use std::sync::mpsc as std_mpsc;

    #[test]
    fn test_pkce_session_and_authorize_url() {
        let session = PkceSession::generate();
        assert_eq!(session.verifier.len(), 64);
        assert_eq!(session.challenge.len(), 43);
        assert_eq!(session.state.len(), 32);
        assert_eq!(session.challenge, pkce_challenge(&session.verifier));

        let known = PkceSession::from_parts(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            "state-xyz",
        );
        assert_eq!(
            known.challenge,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );

        let url = known.default_authorize_url(
            "0123456789abcdef0123456789abcdef",
            "http://192.168.1.20:8989/callback",
        );
        assert!(url.starts_with("https://accounts.spotify.com/authorize?"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(url.contains("state=state-xyz"));
        assert!(url.contains("streaming"));
        assert!(OAuthScopes::contains_all(&OAuthScopes::as_scope_string()));
        assert!(looks_like_client_id("0123456789abcdef0123456789abcdef"));
        assert!(!looks_like_client_id("too_short"));
    }

    #[test]
    fn test_probe_client_id_valid_and_unknown() {
        let mock_valid = MockHttpClient::new();
        mock_valid.stub(
            "/api/token",
            400,
            vec![],
            br#"{"error":"invalid_grant","error_description":"Invalid authorization code"}"#.to_vec(),
        );
        assert_eq!(
            probe_client_id(&mock_valid, "0123456789abcdef0123456789abcdef").unwrap(),
            ClientIdProbe::Valid
        );

        let mock_invalid = MockHttpClient::new();
        mock_invalid.stub(
            "/api/token",
            400,
            vec![],
            br#"{"error":"invalid_client","error_description":"Invalid client"}"#.to_vec(),
        );
        assert_eq!(
            probe_client_id(&mock_invalid, "deadbeefdeadbeefdeadbeefdeadbeef").unwrap(),
            ClientIdProbe::UnknownClientId
        );

        let mock_500 = MockHttpClient::new();
        mock_500.stub("/api/token", 502, vec![], b"Bad Gateway".to_vec());
        assert_eq!(
            probe_client_id(&mock_500, "0123456789abcdef0123456789abcdef").unwrap(),
            ClientIdProbe::Inconclusive
        );
    }

    #[test]
    fn test_token_errors_never_include_response_body() {
        let mock_500 = MockHttpClient::new();
        mock_500.stub(
            "/api/token",
            500,
            vec![],
            b"SECRET_INTERNAL_TOKEN_LEAK".to_vec(),
        );
        let err = exchange_code(
            &mock_500,
            "cid_123",
            "code_123",
            "http://127.0.0.1:8989/callback",
            "verifier_123",
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("SECRET_INTERNAL_TOKEN_LEAK"));
        assert!(msg.contains("500"));

        let mock_400 = MockHttpClient::new();
        mock_400.stub(
            "/api/token",
            400,
            vec![],
            br#"{"error":"weird_error","error_description":"SENSITIVE_AUTH_GRANT_TEXT"}"#.to_vec(),
        );
        let err2 = refresh_token(&mock_400, "cid_123", "ref_123").unwrap_err();
        assert!(!err2.to_string().contains("SENSITIVE_AUTH_GRANT_TEXT"));
    }

    #[test]
    fn test_exchange_and_refresh_token_and_redacted_debug() {
        let mock = MockHttpClient::new();
        mock.stub(
            "/api/token",
            200,
            vec![],
            br#"{"access_token":"ACC_1","refresh_token":"REF_1","expires_in":3600,"scope":"streaming user-read-private"}"#.to_vec(),
        );
        let tok = exchange_code(
            &mock,
            "cid_123",
            "auth_code_abc",
            "http://192.168.1.5:8989/callback",
            "verifier_xyz",
        )
        .unwrap();
        assert_eq!(tok.access_token, "ACC_1");
        assert_eq!(tok.refresh_token, "REF_1");
        assert!(tok.has_scopes(&["streaming", "user-read-private"]));

        let dbg = format!("{:?}", tok);
        assert!(!dbg.contains("ACC_1"));
        assert!(!dbg.contains("REF_1"));
        assert!(dbg.contains("<redacted>"));

        let mock_ref = MockHttpClient::new();
        mock_ref.stub(
            "/api/token",
            200,
            vec![],
            br#"{"access_token":"ACC_2","expires_in":3600}"#.to_vec(),
        );
        let refreshed = refresh_token(&mock_ref, "cid_123", "REF_1").unwrap();
        assert_eq!(refreshed.access_token, "ACC_2");
        assert_eq!(refreshed.refresh_token, "REF_1");
    }

    #[test]
    fn test_token_manager_non_blocking_sign_out_during_slow_refresh() {
        struct SlowRefreshTransport {
            started_tx: Mutex<std_mpsc::Sender<()>>,
            release_rx: Mutex<std_mpsc::Receiver<()>>,
        }
        impl HttpTransport for SlowRefreshTransport {
            fn execute(&self, _req: &HttpRequest) -> Result<HttpResponse> {
                let _ = self.started_tx.lock().unwrap().send(());
                let _ = self.release_rx.lock().unwrap().recv();
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: br#"{"access_token":"NEW_AFTER_SIGNOUT","expires_in":3600}"#.to_vec(),
                })
            }
        }

        let (started_tx, started_rx) = std_mpsc::channel();
        let (release_tx, release_rx) = std_mpsc::channel();
        let transport = Arc::new(SlowRefreshTransport {
            started_tx: Mutex::new(started_tx),
            release_rx: Mutex::new(release_rx),
        });

        let mgr = Arc::new(TokenManager::new(Some(TokenSet {
            client_id: "cid_1".into(),
            access_token: "OLD_TOK".into(),
            refresh_token: "REF_1".into(),
            expires_at_epoch: now_epoch_secs() + 10, // within 60s margin
            scope: "streaming".into(),
        })));

        let mgr_bg = Arc::clone(&mgr);
        let t_bg = Arc::clone(&transport);
        let handle = thread::spawn(move || mgr_bg.ensure_valid_token(t_bg.as_ref()));

        // Wait until background refresh is blocked inside HTTP
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // sign_out() MUST complete immediately without blocking on the in-flight HTTP call!
        let new_gen = mgr.sign_out();
        assert!(!mgr.is_signed_in());
        assert!(new_gen > 1);

        // Unblock HTTP; background refresh MUST discard result and return SignInExpired
        let _ = release_tx.send(());
        let bg_res = handle.join().unwrap();
        assert_eq!(bg_res, Err(Error::SignInExpired));
        assert!(mgr.current_token().is_none());
    }

    fn send_raw_http(port: u16, raw_req: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let _ = stream.write_all(raw_req.as_bytes());
        let mut buf = [0u8; 4096];
        let mut out = Vec::new();
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn http_get_raw(port: u16, path: &str) -> String {
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            path, port
        );
        send_raw_http(port, &req)
    }

    #[test]
    fn test_live_tv_pairing_server_flow_and_csrf_rejection() {
        let (mut server, rx) = TvPairingServer::start(0, None).unwrap();
        let port = server.port();
        assert!(port > 0);

        let qr_url = server.pairing_url("192.168.1.42");
        assert_eq!(qr_url, format!("http://192.168.1.42:{}/", port));
        let qr = QrCode::encode(&qr_url).unwrap();
        assert!(qr.size >= 21);

        // 1. GET / serves dark Spotify mobile pairing page
        let index_resp = http_get_raw(port, "/");
        assert!(index_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(index_resp.contains("Войти через Spotify"));

        // 2. GET /start?client_id=... locks client_id and redirects to Spotify OAuth PKCE
        let start_resp = http_get_raw(port, "/start?client_id=abcdef0123456789abcdef0123456789");
        assert!(start_resp.starts_with("HTTP/1.1 302 Found"));
        assert!(start_resp.contains("Location: https://accounts.spotify.com/authorize?"));
        assert!(start_resp.contains("abcdef0123456789abcdef0123456789"));

        // 2b. Attempting to overwrite bound client_id via second /start is rejected (409)
        let hijack_resp = http_get_raw(port, "/start?client_id=11111111111111111111111111111111");
        assert!(hijack_resp.starts_with("HTTP/1.1 409 Conflict"));

        // 2c. Attempting to overwrite bound redirect_uri on the same client_id is rejected (409)
        let hijack_redir = http_get_raw(
            port,
            "/start?client_id=abcdef0123456789abcdef0123456789&redirect_uri=https%3A%2F%2Fevil.example%2Fcb",
        );
        assert!(hijack_redir.starts_with("HTTP/1.1 409 Conflict"));

        // 3. GET /login with WRONG state -> 400 Bad Request, nothing sent on channel
        let bad_cb = http_get_raw(port, "/login?code=evil_code&state=WRONG_STATE");
        assert!(bad_cb.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(bad_cb.contains("CSRF"));
        assert!(rx.try_recv().is_err());

        // 4. GET /login with VALID state -> 200 OK confirmation + delivers PairingResult
        let expected_pkce = server.pkce();
        let good_path = format!("/login?code=SPOTIFY_CODE_999&state={}", expected_pkce.state);
        let ok_cb = http_get_raw(port, &good_path);
        assert!(ok_cb.starts_with("HTTP/1.1 200 OK"));
        assert!(ok_cb.contains("Подключено"));

        let delivered = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(delivered.code, "SPOTIFY_CODE_999");
        assert_eq!(delivered.state, expected_pkce.state);
        assert_eq!(delivered.client_id, "abcdef0123456789abcdef0123456789");
        assert_eq!(delivered.code_verifier, expected_pkce.verifier);
        assert_eq!(
            delivered.redirect_uri,
            format!("http://127.0.0.1:{}/login", port)
        );

        server.stop();
    }

    #[test]
    fn test_pairing_server_8kb_limit_and_crlf_host_sanitization() {
        // Host sanitizer rejects CRLF, whitespace, slashes, and control characters
        assert_eq!(
            sanitize_host_header(Some("evil.com\r\nX-Injected: 1"), 8989),
            "127.0.0.1:8989"
        );
        assert_eq!(
            sanitize_host_header(Some("evil.com/path"), 8989),
            "127.0.0.1:8989"
        );
        assert_eq!(
            sanitize_host_header(Some("192.168.1.50:8989"), 8989),
            "192.168.1.50:8989"
        );

        let (mut server, _rx) = TvPairingServer::start(0, None).unwrap();
        let port = server.port();

        // Request line > 8192 bytes is rejected with 414 URI Too Long
        let huge_path = format!("/{}", "a".repeat(9000));
        let huge_req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            huge_path, port
        );
        let resp = send_raw_http(port, &huge_req);
        assert!(resp.starts_with("HTTP/1.1 414"));

        // Invalid Host header falls back to 127.0.0.1:<port> in Location redirect
        let bad_host_req = "GET /start?client_id=abcdef0123456789abcdef0123456789 HTTP/1.1\r\nHost: bad host/inject\r\nConnection: close\r\n\r\n";
        let redirect_resp = send_raw_http(port, bad_host_req);
        assert!(redirect_resp.starts_with("HTTP/1.1 302 Found"));
        let expected_cb = format!("127.0.0.1%3A{}%2Flogin", port);
        assert!(redirect_resp.contains(&expected_cb));

        // Port-in-use error mentions port number cleanly
        let err = TvPairingServer::start(port, None).err().unwrap();
        assert!(err.to_string().contains("already in use"));

        server.stop();
    }

    #[test]
    fn test_token_429_rate_limited_and_config_roundtrip() {
        let mock_429 = MockHttpClient::new();
        mock_429.stub(
            "/api/token",
            429,
            vec![("Retry-After".into(), "17".into())],
            b"Too Many Requests".to_vec(),
        );
        let err = refresh_token(&mock_429, "cid_123", "ref_123").unwrap_err();
        assert_eq!(err, Error::RateLimited { retry_after_secs: 17 });

        let mut cfg = AppConfig::default();
        assert!(TokenSet::from_config(&cfg).is_none());
        let ts = TokenSet {
            client_id: "0123456789abcdef0123456789abcdef".into(),
            access_token: "ACC_SAVE".into(),
            refresh_token: "REF_SAVE".into(),
            expires_at_epoch: 1_900_000_000,
            scope: "user-read-private streaming".into(),
        };
        ts.apply_to_config(&mut cfg);
        assert_eq!(TokenSet::from_config(&cfg), Some(ts));
        assert!(OAuthScopes::WEB_SCOPES.contains(&"streaming"));
    }

    #[test]
    fn test_complete_endpoint_csrf_and_fragment_and_unbound_login() {
        let (mut server, rx) = TvPairingServer::start(0, None).unwrap();
        let port = server.port();
        let pkce = server.pkce();

        // /login before /start (empty client_id) must be rejected with 400
        let early = http_get_raw(port, &format!("/login?code=abc&state={}", pkce.state));
        assert!(early.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(rx.try_recv().is_err());

        // Bind client_id via /start
        let start = http_get_raw(port, "/start?client_id=abcdef0123456789abcdef0123456789");
        assert!(start.starts_with("HTTP/1.1 302 Found"));

        // Pairing page / must include hidden CSRF state input for /complete
        let index = http_get_raw(port, "/");
        assert!(index.contains(&format!("name=\"state\" value=\"{}\"", pkce.state)));

        // /complete with raw code and NO state must be rejected (no CSRF bypass)
        let raw_no_state = http_get_raw(port, "/complete?callback_url=RAW_CODE_NO_STATE");
        assert!(raw_no_state.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(rx.try_recv().is_err());

        // /complete with raw code and WRONG form state must be rejected
        let raw_bad_state = http_get_raw(
            port,
            "/complete?callback_url=RAW_CODE_BAD&state=WRONG_STATE",
        );
        assert!(raw_bad_state.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(rx.try_recv().is_err());

        // /complete with raw code and VALID hidden form state succeeds
        let raw_ok = http_get_raw(
            port,
            &format!("/complete?callback_url=RAW_CODE_OK&state={}", pkce.state),
        );
        assert!(raw_ok.starts_with("HTTP/1.1 200 OK"));
        let delivered_raw = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(delivered_raw.code, "RAW_CODE_OK");

        // /complete with URL missing state= must be rejected even if form state is provided
        let missing_state = http_get_raw(
            port,
            &format!(
                "/complete?callback_url=http%3A%2F%2F127.0.0.1%3A8989%2Flogin%3Fcode%3Devil&state={}",
                pkce.state
            ),
        );
        assert!(missing_state.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(rx.try_recv().is_err());

        // /complete with valid URL + #fragment must strip fragment and succeed
        let pasted = format!(
            "http://127.0.0.1:{}/login?code=CODE_FRAG&state={}#_=_",
            port, pkce.state
        );
        let q = spotirust_core::http::url_encode(&pasted);
        let ok = http_get_raw(port, &format!("/complete?callback_url={}", q));
        assert!(ok.starts_with("HTTP/1.1 200 OK"));
        let delivered = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(delivered.code, "CODE_FRAG");

        server.stop();
    }
    #[test]
    fn test_pairing_server_logs_endpoint_and_root_html_section() {
        let (mut srv, _rx) = TvPairingServer::start(0, None).unwrap();
        srv.set_log_provider(Arc::new(|| {
            "[+   0.100] [BOOT] TV ready
[+   0.250] [NATIVE] <connected> & ok".to_string()
        }));
        let port = srv.port();

        let root_resp = http_get_raw(port, "/");
        assert!(root_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(root_resp.contains("Логи ошибок и работы ТВ"));
        assert!(root_resp.contains(r#"<pre id="tv-logs">"#));
        assert!(root_resp.contains("&lt;connected&gt; &amp; ok"));
        // Verify logs section appears after the Redirect URI hint at the bottom
        let hint_idx = root_resp.find("Redirect URI для Spotify Dashboard").unwrap();
        let logs_idx = root_resp.find("Логи ошибок и работы ТВ").unwrap();
        assert!(logs_idx > hint_idx);

        let logs_resp = http_get_raw(port, "/logs");
        assert!(logs_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(logs_resp.contains("text/plain; charset=utf-8"));
        assert!(logs_resp.contains("Cache-Control: no-store"));
        assert!(logs_resp.contains("[+   0.100] [BOOT] TV ready"));
        assert!(logs_resp.contains("[+   0.250] [NATIVE] <connected> & ok"));

        srv.stop();
    }

    #[test]
    fn test_playback_grant_routes_rotation_and_copy_fallback_html() {
        let (mut srv, rx) = TvPairingServer::start(0, None).unwrap();
        let port = srv.port();
        let pb_pkce_1 = srv.playback_pkce();

        // Root HTML contains Playback card + universal HTTP copyText fallback
        let root_resp = http_get_raw(port, "/");
        assert!(root_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(root_resp.contains("Аудио на ТВ (Spotify Connect / Нативный звук)"));
        assert!(root_resp.contains(r#"href="/start-playback""#));
        assert!(root_resp.contains(&format!(
            r#"name="playback_state" value="{}""#,
            pb_pkce_1.state
        )));
        assert!(root_resp.contains("function copyText(text, btn)"));
        assert!(root_resp.contains("document.execCommand('copy')"));
        assert!(root_resp.contains("window.isSecureContext"));

        // GET /start-playback redirects to official Spotify desktop client ID with show_dialog=true
        let start_pb = http_get_raw(port, "/start-playback");
        assert!(start_pb.starts_with("HTTP/1.1 302 Found"));
        assert!(start_pb.contains(PLAYBACK_CLIENT_ID));
        assert!(start_pb.contains("127.0.0.1%3A8898%2Flogin"));
        assert!(start_pb.contains("scope=streaming"));
        assert!(start_pb.contains("show_dialog=true"));
        assert!(start_pb.contains(&pb_pkce_1.state));

        // Wrong CSRF state is rejected
        let bad_pb = http_get_raw(
            port,
            "/complete-playback?callback_url=RAW_CODE&playback_state=WRONG",
        );
        assert!(bad_pb.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(rx.try_recv().is_err());

        // Valid full callback URL succeeds and delivers PairingGrantKind::Playback
        let pasted = format!(
            "http://127.0.0.1:8898/login?code=PB_CODE_1&state={}#_=_",
            pb_pkce_1.state
        );
        let q = spotirust_core::http::url_encode(&pasted);
        let ok_pb = http_get_raw(
            port,
            &format!(
                "/complete-playback?playback_state={}&callback_url={}",
                pb_pkce_1.state, q
            ),
        );
        assert!(ok_pb.starts_with("HTTP/1.1 200 OK"));
        let delivered = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(delivered.kind, PairingGrantKind::Playback);
        assert_eq!(delivered.client_id, PLAYBACK_CLIENT_ID);
        assert_eq!(delivered.redirect_uri, PLAYBACK_REDIRECT_URI);
        assert_eq!(delivered.code, "PB_CODE_1");
        assert_eq!(delivered.code_verifier, pb_pkce_1.verifier);

        // playback_pkce rotated after completion
        let pb_pkce_2 = srv.playback_pkce();
        assert_ne!(pb_pkce_2.state, pb_pkce_1.state);

        // Raw code with new playback_state also works
        let raw_pb = http_get_raw(
            port,
            &format!(
                "/complete-playback?playback_state={}&callback_url=PB_RAW_2",
                pb_pkce_2.state
            ),
        );
        assert!(raw_pb.starts_with("HTTP/1.1 200 OK"));
        let delivered2 = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(delivered2.kind, PairingGrantKind::Playback);
        assert_eq!(delivered2.code, "PB_RAW_2");
        assert_eq!(delivered2.code_verifier, pb_pkce_2.verifier);

        srv.stop();
    }

    #[test]
    fn test_pairing_server_waker_invoked_on_delivery() {
        let (mut srv, rx) = TvPairingServer::start(0, Some("0123456789abcdef0123456789abcdef"))
            .expect("start pairing server");
        let port = srv.port();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        srv.set_waker(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));

        // 1. /complete-playback invokes waker immediately
        let pb_state = srv.playback_pkce().state;
        let resp1 = http_get_raw(
            port,
            &format!(
                "/complete-playback?playback_state={}&callback_url=PB_WAKE",
                pb_state
            ),
        );
        assert!(resp1.starts_with("HTTP/1.1 200 OK"));
        let r1 = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(r1.code, "PB_WAKE");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        // 2. /complete invokes waker immediately
        let web_state = srv.pkce().state;
        let resp2 = http_get_raw(
            port,
            &format!("/complete?state={}&callback_url=WEB_WAKE_1", web_state),
        );
        assert!(resp2.starts_with("HTTP/1.1 200 OK"));
        let r2 = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(r2.code, "WEB_WAKE_1");
        assert_eq!(wakes.load(Ordering::SeqCst), 2);

        // 3. /callback invokes waker immediately
        let resp3 = http_get_raw(
            port,
            &format!("/callback?code=WEB_WAKE_2&state={}", web_state),
        );
        assert!(resp3.starts_with("HTTP/1.1 200 OK"));
        let r3 = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(r3.code, "WEB_WAKE_2");
        assert_eq!(wakes.load(Ordering::SeqCst), 3);

        srv.stop();
    }
}
