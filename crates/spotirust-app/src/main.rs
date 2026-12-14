//! `spotirust` CLI & LG webOS 3.5 TV entry point.

mod app;
mod native_player;

use std::path::PathBuf;
use std::process;


/// LG webOS 3.5 ships glibc < 2.16 without `getauxval`, which modern Rust libstd
/// calls in `stack_overflow::imp::sigstack_size`. Returning 0 falls back to `SIGSTKSZ`.
#[cfg(all(target_os = "linux", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn getauxval(_type: std::os::raw::c_ulong) -> std::os::raw::c_ulong {
    0
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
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
        eprintln!("spotirust error: {}", e);
        process::exit(1);
    }
}
