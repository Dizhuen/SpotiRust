//! `spotirust` CLI & LG webOS 3.5 TV entry point.

mod app;
mod native_player;
#[allow(dead_code)]
mod paginator;
mod session_reads;
mod tv_log;

use std::path::PathBuf;
use std::process;

/// LG webOS 3.5 ships glibc < 2.16 without `getauxval`, which modern Rust libstd
/// calls in `stack_overflow::imp::sigstack_size`. Returning 0 falls back to `SIGSTKSZ`.
#[cfg(all(target_os = "linux", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn getauxval(_type: std::os::raw::c_ulong) -> std::os::raw::c_ulong {
    0
}

/// Custom `getrandom 0.3/0.4` backend for LG webOS 3.5 (Linux 3.10 kernel lacks `SYS_getrandom`).
/// Activated by `--cfg getrandom_backend="custom"` in the ARMv7 webOS CI build.
#[cfg(all(feature = "native-playback", target_arch = "arm", target_os = "linux"))]
#[no_mangle]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), core::num::NonZeroU32> {
    if len == 0 || dest.is_null() {
        return Ok(());
    }
    let bytes = spotirust_core::crypto::random_bytes(len);
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, len);
    Ok(())
}

fn main() {
    tv_log::set_phase(tv_log::PHASE_INIT);
    tv_log::init();

    let args: Vec<String> = std::env::args().collect();
    tv_log::log_line("BOOT", &format!("args={:?}", args));

    let res = if args.iter().any(|a| a == "--self-test") {
        app::run_self_test()
    } else if args.iter().any(|a| a == "--bench-budget") {
        app::run_bench_budget().map(|_| ())
    } else if let Some(pos) = args.iter().position(|a| a == "--render-screens") {
        let out_dir = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/parity_screens"));
        app::run_render_screens(&out_dir).map(|_| ())
    } else {
        app::run_tv_app()
    };

    if let Err(e) = res {
        tv_log::record_crash("main", &format!("spotirust error: {}", e));
        eprintln!("spotirust error: {}", e);
        process::exit(1);
    }
    tv_log::set_phase(tv_log::PHASE_SHUTDOWN);
    tv_log::log_line("SHUTDOWN", "clean exit");
}
