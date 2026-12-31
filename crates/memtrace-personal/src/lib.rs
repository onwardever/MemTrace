//! MemTrace Personal: standalone single-user memory engine backed by SQLite.
//! Shares pure domain logic with `memtrace-core` and `.mtrace` codecs with `memtrace-bundle`.
//! Never depends on PostgreSQL, `sqlx` or `memtrace-store`.

#![deny(clippy::print_stdout)]

pub mod adjudication;
pub mod auth;
pub mod auth_session;
pub mod backup;
pub mod cli;
pub mod db;
pub mod ddl;
pub mod embed;
pub mod engine;
pub mod entity_merge;
pub mod error;
pub mod http_api;
pub mod jobs;
pub mod maintenance;
pub mod memory_control;
pub mod memory_policy;
pub mod mcp;
pub mod papi;
pub mod papi_ops;
pub mod mcp_config_gen;
pub mod papi_mp3;
pub mod progressive;
pub mod search;
pub mod serve_runner;
pub mod mtrace_export;
pub mod mtrace_import;
pub mod transfer_keys;

pub use engine::PersonalEngine;
pub use error::{LocalResult, PersonalError};
