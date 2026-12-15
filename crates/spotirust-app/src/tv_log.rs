//! File-based runtime and crash logging to `/tmp` (with `/var/tmp` fallback and
//! optional persistent secondary app directory) on LG webOS TV.
//!
//! Writes:
//! - `/tmp/spotirust.log` (fallback `/var/tmp/spotirust.log`) + optional `<dir>/spotirust.log`:
//!   timestamped lifecycle & event log (truncated on each launch, capped at 256 KB).
//! - `/tmp/spotirust_crash.log` (fallback `/var/tmp/spotirust_crash.log`) + optional
//!   `<dir>/spotirust_crash.log`: panic hook + POSIX fatal signal crash log.
//! - Also mirrors lines to `stderr` for SSH / webOS journal visibility.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

pub const RUNTIME_LOG_PATH: &str = "/tmp/spotirust.log";
pub const FALLBACK_RUNTIME_LOG_PATH: &str = "/var/tmp/spotirust.log";
pub const CRASH_LOG_PATH: &str = "/tmp/spotirust_crash.log";
pub const FALLBACK_CRASH_LOG_PATH: &str = "/var/tmp/spotirust_crash.log";
const MAX_LOG_BYTES: usize = 256 * 1024;
const MAX_EARLY_BUFFER_BYTES: usize = 32 * 1024;
const MAX_RING_LINES: usize = 400;

struct LoggerState {
    start: Instant,
    primary_file: Option<File>,
    primary_path: String,
    secondary_file: Option<File>,
    secondary_path: Option<PathBuf>,
    secondary_crash_path: Option<PathBuf>,
    early_buffer: Vec<u8>,
    ring: VecDeque<String>,
    written: usize,
}

static LOGGER: Mutex<Option<LoggerState>> = Mutex::new(None);

/// Compact phase table so the async-signal-safe POSIX crash handler can report
/// the exact last execution phase without allocating or locking.
const PHASES: &[&str] = &[
    "init",
    "config_load",
    "audio_init",
    "surface_open",
    "atlas_upload",
    "native_player_start",
    "event_loop",
    "texture_upload",
    "render_frame",
    "shutdown",
];

static CURRENT_PHASE: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub fn set_phase(phase_idx: usize) {
    CURRENT_PHASE.store(phase_idx.min(PHASES.len() - 1), Ordering::Relaxed);
}

pub const PHASE_INIT: usize = 0;
pub const PHASE_CONFIG_LOAD: usize = 1;
pub const PHASE_AUDIO_INIT: usize = 2;
pub const PHASE_SURFACE_OPEN: usize = 3;
pub const PHASE_ATLAS_UPLOAD: usize = 4;
pub const PHASE_NATIVE_PLAYER_START: usize = 5;
pub const PHASE_EVENT_LOOP: usize = 6;
pub const PHASE_TEXTURE_UPLOAD: usize = 7;
pub const PHASE_RENDER_FRAME: usize = 8;
pub const PHASE_SHUTDOWN: usize = 9;

#[cfg(unix)]
fn chmod_world_rw(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666));
}

#[cfg(not(unix))]
fn chmod_world_rw(_path: &Path) {}

fn open_log_file(path: &Path, truncate: bool) -> Option<File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if truncate {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    match opts.open(path) {
        Ok(file) => {
            chmod_world_rw(path);
            Some(file)
        }
        Err(_) => None,
    }
}

fn open_primary_runtime_log() -> (Option<File>, String) {
    let primary = Path::new(RUNTIME_LOG_PATH);
    if let Some(f) = open_log_file(primary, true) {
        return (Some(f), RUNTIME_LOG_PATH.to_string());
    }
    let fallback = Path::new(FALLBACK_RUNTIME_LOG_PATH);
    if let Some(f) = open_log_file(fallback, true) {
        return (Some(f), FALLBACK_RUNTIME_LOG_PATH.to_string());
    }
    (None, "<stderr-only>".to_string())
}

fn write_crash_file(path: &Path, msg: &str, append: bool) -> bool {
    if let Some(mut f) = open_log_file(path, !append) {
        let ok = f.write_all(msg.as_bytes()).is_ok();
        let _ = f.flush();
        return ok;
    }
    false
}

fn write_crash_everywhere(msg: &str, append: bool) {
    if !write_crash_file(Path::new(CRASH_LOG_PATH), msg, append) {
        let _ = write_crash_file(Path::new(FALLBACK_CRASH_LOG_PATH), msg, append);
    }
    // Use try_lock() so a panic while holding LOGGER never self-deadlocks.
    let secondary_crash = match LOGGER.try_lock() {
        Ok(g) => g.as_ref().and_then(|s| s.secondary_crash_path.clone()),
        Err(std::sync::TryLockError::Poisoned(e)) => {
            e.into_inner()
                .as_ref()
                .and_then(|s| s.secondary_crash_path.clone())
        }
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    if let Some(sec_path) = secondary_crash {
        let _ = write_crash_file(&sec_path, msg, append);
    }
}

/// Initializes `/tmp/spotirust.log` (with `/var/tmp/spotirust.log` fallback),
/// installs the panic hook writing to `/tmp/spotirust_crash.log` (and secondary dir if set),
/// and registers async-signal-safe POSIX fatal signal handlers on Unix.
pub fn init() {
    let primary_path_msg = {
        let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let (primary_file, primary_path) = open_primary_runtime_log();
            let msg = primary_path.clone();
            *guard = Some(LoggerState {
                start: Instant::now(),
                primary_file,
                primary_path,
                secondary_file: None,
                secondary_path: None,
                secondary_crash_path: None,
                early_buffer: Vec::new(),
                ring: VecDeque::with_capacity(MAX_RING_LINES),
                written: 0,
            });
            msg
        } else if let Some(ref s) = *guard {
            s.primary_path.clone()
        } else {
            String::new()
        }
    };

    std::panic::set_hook(Box::new(|info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let phase = PHASES
            .get(CURRENT_PHASE.load(Ordering::Relaxed))
            .copied()
            .unwrap_or("unknown");
        let msg = format!(
            "[SpotiRust PANIC] thread={} phase={} {}\n",
            thread_name, phase, info
        );
        write_crash_everywhere(&msg, false);
        try_log_line("PANIC", &msg);
        eprint!("{}", msg);
    }));

    #[cfg(unix)]
    install_signal_handlers();

    log_line(
        "BOOT",
        &format!("SpotiRust logger initialized ({})", primary_path_msg),
    );
}

/// Attaches a persistent secondary log directory (e.g. `config_dir`) so logs are written
/// to BOTH `/tmp/spotirust.log` AND `<dir>/spotirust.log`, and crashes are also recorded
/// in `<dir>/spotirust_crash.log`. Any early boot lines logged before this call are
/// immediately replayed into `<dir>/spotirust.log`.
#[allow(dead_code)]
pub fn add_secondary_log_dir(dir: &Path) {
    let runtime_path = dir.join("spotirust.log");
    let crash_path = dir.join("spotirust_crash.log");

    let mut attached = false;
    {
        let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let (primary_file, primary_path) = open_primary_runtime_log();
            *guard = Some(LoggerState {
                start: Instant::now(),
                primary_file,
                primary_path,
                secondary_file: None,
                secondary_path: None,
                secondary_crash_path: None,
                early_buffer: Vec::new(),
                ring: VecDeque::with_capacity(MAX_RING_LINES),
                written: 0,
            });
        }
        if let Some(ref mut state) = *guard {
            if let Some(mut sec_file) = open_log_file(&runtime_path, true) {
                if !state.early_buffer.is_empty() {
                    let _ = sec_file.write_all(&state.early_buffer);
                    let _ = sec_file.flush();
                    state.early_buffer.clear();
                }
                state.secondary_file = Some(sec_file);
                state.secondary_path = Some(runtime_path.clone());
                state.secondary_crash_path = Some(crash_path.clone());
                attached = true;
            }
        }
    }

    if attached {
        log_line(
            "BOOT",
            &format!(
                "Secondary log enabled: {} (crash: {})",
                runtime_path.display(),
                crash_path.display()
            ),
        );
    } else {
        log_line(
            "BOOT",
            &format!(
                "Failed to open secondary log at {}",
                runtime_path.display()
            ),
        );
    }
}

fn push_ring_line(ring: &mut VecDeque<String>, line: &str) {
    if ring.len() >= MAX_RING_LINES {
        ring.pop_front();
    }
    ring.push_back(line.trim_end_matches('\n').to_string());
}

fn write_line_locked(guard: &mut Option<LoggerState>, tag: &str, msg: &str) -> Option<String> {
    if let Some(ref mut state) = *guard {
        let elapsed = state.start.elapsed();
        let line = format!(
            "[+{:4}.{:03}] [{}] {}\n",
            elapsed.as_secs(),
            elapsed.subsec_millis(),
            tag,
            msg.trim_end()
        );
        push_ring_line(&mut state.ring, &line);
        if state.written < MAX_LOG_BYTES {
            let bytes = line.as_bytes();
            let mut wrote_any = false;
            if let Some(ref mut f) = state.primary_file {
                if f.write_all(bytes).is_ok() {
                    let _ = f.flush();
                    wrote_any = true;
                }
            }
            if let Some(ref mut sec) = state.secondary_file {
                if sec.write_all(bytes).is_ok() {
                    let _ = sec.flush();
                    wrote_any = true;
                }
            } else if state.early_buffer.len().saturating_add(bytes.len()) <= MAX_EARLY_BUFFER_BYTES
            {
                state.early_buffer.extend_from_slice(bytes);
            }
            if wrote_any {
                state.written = state.written.saturating_add(bytes.len());
            }
        }
        Some(line)
    } else {
        Some(format!("[+   0.000] [{}] {}\n", tag, msg.trim_end()))
    }
}

/// Returns up to the last `MAX_RING_LINES` (400) logged lines joined by `\n`
/// for live display on the TV local diagnostics page (`http://<TV_IP>:8989/`).
pub fn recent_lines() -> String {
    let guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    match *guard {
        Some(ref state) => state
            .ring
            .iter()
            .cloned()
            .collect::<Vec<String>>()
            .join("\n"),
        None => String::new(),
    }
}

/// Non-blocking log attempt for panic/crash paths (never deadlocks if LOGGER is held).
fn try_log_line(tag: &str, msg: &str) {
    let formatted = match LOGGER.try_lock() {
        Ok(mut guard) => write_line_locked(&mut guard, tag, msg),
        Err(std::sync::TryLockError::Poisoned(e)) => {
            let mut guard = e.into_inner();
            write_line_locked(&mut guard, tag, msg)
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            Some(format!("[+   0.000] [{}] {}\n", tag, msg.trim_end()))
        }
    };
    if let Some(line) = formatted {
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

/// Appends a single timestamped line to `/tmp/spotirust.log`, the secondary log file
/// (if configured), and `stderr`. Recovers from a poisoned mutex so logging stays alive.
pub fn log_line(tag: &str, msg: &str) {
    let formatted = {
        let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
        write_line_locked(&mut guard, tag, msg)
    };

    if let Some(line) = formatted {
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

/// Records a caught panic or fatal error directly into `/tmp/spotirust_crash.log`
/// (with `/var/tmp` fallback and secondary dir if configured) without terminating the process.
#[allow(dead_code)]
pub fn record_crash(context: &str, details: &str) {
    let phase = PHASES
        .get(CURRENT_PHASE.load(Ordering::Relaxed))
        .copied()
        .unwrap_or("unknown");
    let msg = format!(
        "[SpotiRust CRASH] context={} phase={} {}\n",
        context, phase, details
    );
    write_crash_everywhere(&msg, true);
    try_log_line("CRASH", &msg);
}

#[cfg(unix)]
mod unix_signals {
    use super::{CURRENT_PHASE, PHASES};
    use std::os::raw::{c_char, c_int, c_void};
    use std::sync::atomic::Ordering;

    const O_WRONLY: c_int = 1;
    const O_CREAT: c_int = 0o100;
    const O_TRUNC: c_int = 0o1000;

    const SIGILL: c_int = 4;
    const SIGABRT: c_int = 6;
    const SIGBUS: c_int = 7;
    const SIGFPE: c_int = 8;
    const SIGSEGV: c_int = 11;
    const SIG_DFL: usize = 0;

    extern "C" {
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
        fn signal(sig: c_int, handler: usize) -> usize;
        fn raise(sig: c_int) -> c_int;
    }

    extern "C" fn fatal_signal_handler(sig: c_int) {
        unsafe {
            let primary = b"/tmp/spotirust_crash.log\0";
            let fallback = b"/var/tmp/spotirust_crash.log\0";
            let mut fd = open(
                primary.as_ptr() as *const c_char,
                O_WRONLY | O_CREAT | O_TRUNC,
                0o666,
            );
            if fd < 0 {
                fd = open(
                    fallback.as_ptr() as *const c_char,
                    O_WRONLY | O_CREAT | O_TRUNC,
                    0o666,
                );
            }
            if fd >= 0 {
                let prefix = b"[SpotiRust SIGNAL] sig=";
                let _ = write(fd, prefix.as_ptr() as *const c_void, prefix.len());

                let mut num_buf = [0u8; 12];
                let mut n = if sig < 0 { 0 } else { sig as u32 };
                let mut pos = num_buf.len();
                if n == 0 {
                    pos -= 1;
                    num_buf[pos] = b'0';
                } else {
                    while n > 0 && pos > 0 {
                        pos -= 1;
                        num_buf[pos] = b'0' + (n % 10) as u8;
                        n /= 10;
                    }
                }
                let _ = write(
                    fd,
                    num_buf[pos..].as_ptr() as *const c_void,
                    num_buf.len() - pos,
                );

                let mid = b" phase=";
                let _ = write(fd, mid.as_ptr() as *const c_void, mid.len());
                let idx = CURRENT_PHASE.load(Ordering::Relaxed);
                let phase = PHASES.get(idx).copied().unwrap_or("unknown").as_bytes();
                let _ = write(fd, phase.as_ptr() as *const c_void, phase.len());

                let nl = b"\n";
                let _ = write(fd, nl.as_ptr() as *const c_void, nl.len());
                let _ = close(fd);
            }

            signal(sig, SIG_DFL);
            raise(sig);
        }
    }

    pub fn install_signal_handlers() {
        let handler = fatal_signal_handler as *const () as usize;
        unsafe {
            for sig in [SIGSEGV, SIGABRT, SIGILL, SIGBUS, SIGFPE] {
                signal(sig, handler);
            }
        }
    }
}

#[cfg(unix)]
use unix_signals::install_signal_handlers;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_lines_captures_logged_lines_and_respects_ring_cap() {
        init();
        for i in 0..(MAX_RING_LINES + 25) {
            log_line("RING_TEST", &format!("entry-{}", i));
        }
        let dump = recent_lines();
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), MAX_RING_LINES);
        assert!(lines.last().unwrap().contains(&format!("entry-{}", MAX_RING_LINES + 24)));
        assert!(!dump.contains("entry-0\n"));
    }
}
