//! File-based runtime and crash logging to `/tmp` on LG webOS TV (modeled on RustTube).
//!
//! Writes:
//! - `/tmp/spotirust.log`: timestamped lifecycle & event log (truncated on each launch, capped at 256 KB).
//! - `/tmp/spotirust_crash.log`: panic hook + POSIX fatal signal (`SIGSEGV`/`SIGABRT`/`SIGILL`/`SIGBUS`/`SIGFPE`) crash log.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

pub const RUNTIME_LOG_PATH: &str = "/tmp/spotirust.log";
pub const CRASH_LOG_PATH: &str = "/tmp/spotirust_crash.log";
const MAX_LOG_BYTES: usize = 256 * 1024;

struct LoggerState {
    start: Instant,
    file: Option<File>,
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

/// Initializes `/tmp/spotirust.log`, installs the panic hook writing to `/tmp/spotirust_crash.log`,
/// and registers async-signal-safe POSIX fatal signal handlers on Unix.
pub fn init() {
    if let Ok(mut guard) = LOGGER.lock() {
        if guard.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(RUNTIME_LOG_PATH)
                .ok();
            *guard = Some(LoggerState {
                start: Instant::now(),
                file,
                written: 0,
            });
        }
    }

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
        let _ = std::fs::write(CRASH_LOG_PATH, &msg);
        log_line("PANIC", &msg);
        eprint!("{}", msg);
    }));

    #[cfg(unix)]
    install_signal_handlers();

    log_line("BOOT", "SpotiRust logger initialized (/tmp/spotirust.log)");
}

/// Appends a single timestamped line to `/tmp/spotirust.log`.
pub fn log_line(tag: &str, msg: &str) {
    if let Ok(mut guard) = LOGGER.lock() {
        if let Some(ref mut state) = *guard {
            if state.written >= MAX_LOG_BYTES {
                return;
            }
            let elapsed = state.start.elapsed();
            let line = format!(
                "[+{:4}.{:03}] [{}] {}\n",
                elapsed.as_secs(),
                elapsed.subsec_millis(),
                tag,
                msg.trim_end()
            );
            if let Some(ref mut f) = state.file {
                if f.write_all(line.as_bytes()).is_ok() {
                    let _ = f.flush();
                    state.written = state.written.saturating_add(line.len());
                }
            }
        }
    }
}

/// Records a caught panic or fatal error directly into `/tmp/spotirust_crash.log`
/// without terminating the process.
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
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(CRASH_LOG_PATH)
    {
        let _ = f.write_all(msg.as_bytes());
        let _ = f.flush();
    }
    log_line("CRASH", &msg);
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
            let path = b"/tmp/spotirust_crash.log\0";
            let fd = open(
                path.as_ptr() as *const c_char,
                O_WRONLY | O_CREAT | O_TRUNC,
                0o644,
            );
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
        let handler = fatal_signal_handler as usize;
        unsafe {
            for sig in [SIGSEGV, SIGABRT, SIGILL, SIGBUS, SIGFPE] {
                signal(sig, handler);
            }
        }
    }
}

#[cfg(unix)]
use unix_signals::install_signal_handlers;
