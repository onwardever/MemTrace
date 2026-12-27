//! `.mtrace` v1 logical package export/import, signing, encryption, OCI artifacts
//! and external system adapters.

pub mod adapters;
pub mod archive;
pub mod bundle;
pub mod crypto;
pub mod oci;
pub mod parquet_io;
pub mod s3_store;
pub mod transfer;
pub mod verify;

pub use transfer::{TransferConfig, TransferService};

pub type MResult<T> = Result<T, memtrace_store::StoreError>;

pub use memtrace_store::StoreError;
