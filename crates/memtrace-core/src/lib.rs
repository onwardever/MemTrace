//! Pure domain logic for MemTrace. This crate has zero database and network I/O
//! dependencies: all functions are deterministic and unit-testable in isolation.

pub mod adjudication;
pub mod conflict;
pub mod context_pack;
pub mod domain;
pub mod embed;
pub mod embed_hash;
pub mod erasure;
pub mod error;
pub mod hash;
pub mod mcp_summary;
pub mod policy;
pub mod memory_policy;
pub mod progressive;
pub mod procedure;
pub mod s3;
pub mod schemas;
pub mod search_text;
pub mod signing;
pub mod temporal;
pub mod types;
pub mod workflow;

pub use error::{CoreError, DomainIssue};
pub type DomainResult<T> = Result<T, Vec<DomainIssue>>;
