//! Pure `.mtrace` packaging, age encryption, vector Parquet codecs and offline
//! package verification. Zero database and network I/O dependencies.

pub mod archive;
pub mod bundle;
pub mod crypto;
pub mod error;
pub mod parquet_io;
pub mod verify;

pub use error::{PackError, PResult};
