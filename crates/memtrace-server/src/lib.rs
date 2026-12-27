pub mod app;
pub mod authn;
pub mod bench;
pub mod cli;
pub mod console_api;
pub mod console_ui;
pub mod config;
pub mod doctor;
pub mod http;
pub mod mcp_handler;
pub mod metrics;
pub mod stdio;

pub use app::{build_runtime, build_runtime_with_store, AppState};
pub use config::MemTraceConfig;
