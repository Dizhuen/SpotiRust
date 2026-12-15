//! Persistent application configuration with atomic save (`0o600` `.tmp` + rename + dir fsync),
//! orphan cleanup on failure, `persistent_dir()` helper, and redacted `Debug` output.

use crate::error::Result;
use crate::i18n::Lang;
use crate::json::JsonValue;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const WEBOS_PERSISTENT_APP_DIR: &str =
    "/media/developer/apps/usr/palm/applications/com.spotirust.app";

#[derive(Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub client_id: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_expires_epoch: u64,
    pub oauth_scope: Option<String>,
    pub audio_quality: String,
    pub normalize_volume: bool,
    pub autoplay: bool,
    pub language: Lang,
    pub device_name: String,
    pub devmode_url: String,
    pub last_volume: u8,
    pub crossfade_secs: u8,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            access_token: None,
            refresh_token: None,
            token_expires_epoch: 0,
            oauth_scope: None,
            audio_quality: "high".to_string(),
            normalize_volume: true,
            autoplay: true,
            language: Lang::Ru,
            device_name: "LG webOS TV".to_string(),
            devmode_url: String::new(),
            last_volume: 65,
            crossfade_secs: 0,
        }
    }
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let access_redacted = self.access_token.as_ref().map(|_| "<redacted>");
        let refresh_redacted = self.refresh_token.as_ref().map(|_| "<redacted>");
        f.debug_struct("AppConfig")
            .field("client_id", &self.client_id)
            .field("access_token", &access_redacted)
            .field("refresh_token", &refresh_redacted)
            .field("token_expires_epoch", &self.token_expires_epoch)
            .field("oauth_scope", &self.oauth_scope)
            .field("audio_quality", &self.audio_quality)
            .field("normalize_volume", &self.normalize_volume)
            .field("autoplay", &self.autoplay)
            .field("language", &self.language)
            .field("device_name", &self.device_name)
            .field("devmode_url", &self.devmode_url)
            .field("last_volume", &self.last_volume)
            .field("crossfade_secs", &self.crossfade_secs)
            .finish()
    }
}

/// Returns the persistent data/config directory for SpotiRust:
/// - `/media/developer/apps/usr/palm/applications/com.spotirust.app/data` on webOS if writable
/// - Otherwise `$XDG_CONFIG_HOME/spotirust`
/// - Otherwise `$HOME/.config/spotirust`
pub fn persistent_dir() -> PathBuf {
    let webos_app = Path::new(WEBOS_PERSISTENT_APP_DIR);
    if webos_app.is_dir() {
        let webos_data = webos_app.join("data");
        if fs::create_dir_all(&webos_data).is_ok() {
            let probe = webos_data.join(".write_probe");
            if fs::File::create(&probe).is_ok() {
                let _ = fs::remove_file(&probe);
                return webos_data;
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("spotirust");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config").join("spotirust");
        }
    }
    PathBuf::from(".spotirust")
}

impl AppConfig {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object(vec![
            ("client_id", JsonValue::String(self.client_id.clone())),
            (
                "access_token",
                match &self.access_token {
                    Some(t) => JsonValue::String(t.clone()),
                    None => JsonValue::Null,
                },
            ),
            (
                "refresh_token",
                match &self.refresh_token {
                    Some(t) => JsonValue::String(t.clone()),
                    None => JsonValue::Null,
                },
            ),
            (
                "token_expires_epoch",
                JsonValue::Number(self.token_expires_epoch as f64),
            ),
            (
                "oauth_scope",
                match &self.oauth_scope {
                    Some(s) => JsonValue::String(s.clone()),
                    None => JsonValue::Null,
                },
            ),
            (
                "audio_quality",
                JsonValue::String(self.audio_quality.clone()),
            ),
            ("normalize_volume", JsonValue::Bool(self.normalize_volume)),
            ("autoplay", JsonValue::Bool(self.autoplay)),
            (
                "language",
                JsonValue::String(self.language.code().to_string()),
            ),
            ("device_name", JsonValue::String(self.device_name.clone())),
            ("devmode_url", JsonValue::String(self.devmode_url.clone())),
            ("last_volume", JsonValue::Number(self.last_volume as f64)),
            ("crossfade_secs", JsonValue::Number(self.crossfade_secs as f64)),
        ])
    }

    pub fn from_json(val: &JsonValue) -> Self {
        let mut cfg = Self::default();
        if let Some(s) = val.get("client_id").and_then(JsonValue::as_str) {
            cfg.client_id = s.to_string();
        }
        if let Some(s) = val.get("access_token").and_then(JsonValue::as_str) {
            if !s.is_empty() {
                cfg.access_token = Some(s.to_string());
            }
        }
        if let Some(s) = val.get("refresh_token").and_then(JsonValue::as_str) {
            if !s.is_empty() {
                cfg.refresh_token = Some(s.to_string());
            }
        }
        if let Some(v) = val.get("token_expires_epoch").and_then(JsonValue::as_u64) {
            cfg.token_expires_epoch = v;
        }
        if let Some(s) = val.get("oauth_scope").and_then(JsonValue::as_str) {
            if !s.is_empty() {
                cfg.oauth_scope = Some(s.to_string());
            }
        }
        if let Some(s) = val.get("audio_quality").and_then(JsonValue::as_str) {
            if !s.is_empty() {
                cfg.audio_quality = s.to_string();
            }
        }
        if let Some(b) = val.get("normalize_volume").and_then(JsonValue::as_bool) {
            cfg.normalize_volume = b;
        }
        if let Some(b) = val.get("autoplay").and_then(JsonValue::as_bool) {
            cfg.autoplay = b;
        }
        if let Some(s) = val.get("language").and_then(JsonValue::as_str) {
            cfg.language = Lang::from_code(s);
        }
        if let Some(s) = val.get("device_name").and_then(JsonValue::as_str) {
            if !s.is_empty() {
                cfg.device_name = s.to_string();
            }
        }
        if let Some(s) = val.get("devmode_url").and_then(JsonValue::as_str) {
            cfg.devmode_url = s.to_string();
        }
        if let Some(v) = val.get("last_volume").and_then(JsonValue::as_u64) {
            cfg.last_volume = v.min(100) as u8;
        }
        if let Some(v) = val.get("crossfade_secs").and_then(JsonValue::as_u64) {
            cfg.crossfade_secs = v.min(12) as u8;
        }
        cfg
    }

    /// Atomically writes configuration to `path` via `<path>.tmp` (`0o600` on Unix) + `rename`
    /// + parent directory `sync_all` for power-loss durability on LG webOS flash.
    /// Removes `<path>.tmp` on any write, sync, or rename failure.
    pub fn save(&self, path: &Path) -> Result<()> {
        let parent_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent_dir {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = tmp_path_for(path);
        let serialized = self.to_json().to_json_string();

        let write_result: std::io::Result<()> = (|| {
            // Unlink any stale temp file or symlink before creating a fresh 0o600 file.
            let _ = fs::remove_file(&tmp_path);
            let mut f = open_private_file(&tmp_path)?;
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
            }
            f.write_all(serialized.as_bytes())?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp_path, path)?;
            #[cfg(unix)]
            {
                let dir = parent_dir.unwrap_or_else(|| Path::new("."));
                let _ = fs::File::open(dir).and_then(|d| d.sync_all());
            }
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    /// Loads configuration from `path`.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        let val = JsonValue::parse(&raw)?;
        Ok(Self::from_json(&val))
    }

    /// Loads configuration from `path`, returning `AppConfig::default()` if missing or unreadable.
    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).unwrap_or_default()
    }
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_config_atomic_roundtrip_permissions_and_debug_redaction() {
        let mut cfg = AppConfig::default();
        cfg.client_id = "my_client_123".into();
        cfg.access_token = Some("SECRET_ACCESS_TOKEN_XYZ".into());
        cfg.refresh_token = Some("SECRET_REFRESH_TOKEN_ABC".into());
        cfg.token_expires_epoch = 1_900_000_000;
        cfg.oauth_scope = Some("user-read-private streaming".into());
        cfg.audio_quality = "very_high".into();
        cfg.normalize_volume = false;
        cfg.autoplay = false;
        cfg.language = Lang::En;
        cfg.device_name = "Living Room OLED".into();
        cfg.devmode_url = "http://192.168.1.50:8080".into();
        cfg.last_volume = 82;

        // Debug MUST NOT contain token secrets
        let dbg = format!("{:?}", cfg);
        assert!(!dbg.contains("SECRET_ACCESS_TOKEN_XYZ"));
        assert!(!dbg.contains("SECRET_REFRESH_TOKEN_ABC"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("Living Room OLED"));

        // Atomic save + load round-trip
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("spotirust_cfg_{}.json", nonce));
        cfg.save(&path).unwrap();
        assert!(!tmp_path_for(&path).exists());

        #[cfg(unix)]
        {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded, cfg);
        let _ = fs::remove_file(&path);

        // persistent_dir returns a non-empty path
        assert!(!persistent_dir().as_os_str().is_empty());
    }
}
