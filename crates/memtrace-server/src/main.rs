#[tokio::main]
async fn main() {
    if let Err(e) = memtrace_server::cli::run_from_args().await {
        eprintln!("memtrace error: {e:#}");
        std::process::exit(1);
    }
}
