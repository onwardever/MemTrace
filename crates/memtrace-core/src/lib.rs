//! Pure domain logic for MemTrace. This crate has zero database and network I/O
//! dependencies: all functions are deterministic and unit-testable in isolation.

pub mod conflict;
pub mod domain;
pub mod error;
pub mod hash;
pub mod policy;
pub mod schemas;
pub mod signing;
pub mod temporal;
pub mod types;
pub mod workflow;

pub use error::{CoreError, DomainIssue};
pub type DomainResult<T> = Result<T, Vec<DomainIssue>>;
