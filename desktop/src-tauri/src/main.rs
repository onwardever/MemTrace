#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if memtrace_personal::cli::looks_like_cli_args(&args[1..]) {
        memtrace_personal::cli::init_tracing_stderr();
        let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("failed to build tokio runtime for CLI mode: {e}");
                std::process::exit(1);
            }
        };
        if let Err(e) = rt.block_on(memtrace_personal::cli::run_with_os_args(args)) {
            eprintln!("Error: {e:?}");
            std::process::exit(1);
        }
        return;
    }
    memtrace_personal_desktop::run();
}
