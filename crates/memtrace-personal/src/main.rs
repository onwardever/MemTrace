#![deny(clippy::print_stdout)]

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    memtrace_personal::cli::init_tracing_stderr();
    memtrace_personal::cli::run_with_os_args(std::env::args_os()).await
}
