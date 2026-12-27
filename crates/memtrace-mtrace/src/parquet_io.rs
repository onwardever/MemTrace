use crate::{MResult, StoreError};

pub use memtrace_bundle::parquet_io::VectorRow;

pub fn write_vectors_parquet(rows: &[VectorRow]) -> MResult<Vec<u8>> {
    memtrace_bundle::parquet_io::write_vectors_parquet(rows).map_err(StoreError::from)
}

pub fn read_vectors_parquet(raw: Vec<u8>) -> MResult<Vec<VectorRow>> {
    memtrace_bundle::parquet_io::read_vectors_parquet(raw).map_err(StoreError::from)
}
