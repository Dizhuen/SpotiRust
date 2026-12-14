# SpotiRust

Native, zero-dependency (`std`-only) Rust Spotify TV client for **LG webOS TV 3.5** (ARMv7 / Mali-450 GLES2), designed for strict `< 40 MB` RAM and 60 fps UI budgets.

## Architecture

- `crates/spotirust-core`: `libcurl` dynamic FFI HTTP client, recursive-descent JSON parser/serializer, SHA-1/SHA-256/HMAC-SHA1/AES-128-CTR, pure-`std` JPEG decoder, QR code encoder (Versions 1–10), byte-bounded LRU cache, atomic config persistence, EN/RU localization.
- `crates/spotirust-auth`: OAuth 2.0 PKCE (`S256`), Spotify Client ID pre-flight probe, non-blocking single-flight `TokenManager`, hardened localhost `TvPairingServer` (8 KB request limit, Host/CRLF sanitization).
- `crates/spotirust-api`: Spotify Web API client with 401 single-retry, client-wide 429 `Retry-After` cooldown, `QUOTA_EXCEEDED` detection, Home feed cache, Dev Mode search + `SearchGeneration` cancellation, Track Radio fallback, adaptive `PollingScheduler`.
- `crates/spotirust-queue`: Two-tier `SmartQueue` (`playing_next` + `next_up`), optimistic UI `mutation_seq` guard, wraparound loop-padding strip, atomic snapshot persistence.
- `crates/spotirust-lyrics`: Spotify `color-lyrics` + LRCLIB exact/search fallback, LRC timestamp parser, 60 fps binary-search line sync, bounded disk cache.
- `crates/spotirust-connect`: mDNS `_spotify-connect._tcp.local.` responder (`SO_REUSEADDR`/`SO_REUSEPORT`), `/zc` Zeroconf server (768-bit DH, outer AES-128-CTR + inner PBKDF2-HMAC-SHA1/AES-192-ECB credential decryption), `JamManager` + LAN invite responder.
- `crates/spotirust-audio`: LG webOS `StarfishMediaAPIs` & `libNDL_directmedia.so.1` FFI backends, 7-second stall detector with exponential backoff, immediate seek flush, gapless handoff, anti-clipping ReplayGain, 60 fps interpolated clock.
- `crates/spotirust-webos`: 1280×720 EGL/GLES2 renderer (`SdfRect` focus strokes, 9-slice rounded rects, `highp` UV font shader, double-buffered VBO ring), LG Magic Remote D-pad/color-key/air-mouse input.
- `crates/spotirust-ui`: 10 Spotify TV screens (`Home`, `Now Playing`, `Lyrics`, `Queue`, `Library`, `Search`, `Radio`, `Jam`, `Devices`, `Login`) + 1920×1080 software PNG renderer.
- `crates/spotirust-app`: Main binary (`spotirust`) with 2-thread `ImageDecoderPool`, non-blocking `AppWorker`, `--self-test`, `--bench-budget`, and `--render-screens`.

## Verification

```bash
RUSTFLAGS="-D warnings" cargo test --workspace
cargo run --bin spotirust -- --self-test
cargo run --bin spotirust -- --bench-budget
cargo run --bin spotirust -- --render-screens target/parity_screens
python3 scripts/verify_ui_parity.py target/parity_screens
```

## Packaging

LG webOS `.ipk` builds are automated via `.github/workflows/webos-release.yml` and `packaging/webos/build-ipk.sh`.
