//! `timeshare`: share dev processes between Claude Code sessions.

fn main() -> std::process::ExitCode {
    // The plugin shim's loop guard must not reach supervisors or services. SAFETY: main
    // is still single-threaded here, so no other thread reads the environment.
    unsafe { std::env::remove_var("TIMESHARE_SHIM_ACTIVE") };
    timeshare_cli::run()
}
