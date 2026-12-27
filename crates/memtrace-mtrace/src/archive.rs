use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{MResult, StoreError};

pub use memtrace_bundle::archive::{
    is_age_encrypted, is_zstd, valid_package_member_path, DEFAULT_MAX_FILES, DEFAULT_MAX_LINE_BYTES,
    DEFAULT_MAX_SINGLE_BYTES, DEFAULT_MAX_TOTAL_BYTES,
};

pub fn write_dir_package(files: &BTreeMap<String, Vec<u8>>, dir: &Path) -> MResult<()> {
    memtrace_bundle::archive::write_dir_package(files, dir).map_err(StoreError::from)
}

pub fn read_dir_package(dir: &Path, manifest_bytes: &[u8]) -> MResult<BTreeMap<String, Vec<u8>>> {
    memtrace_bundle::archive::read_dir_package(dir, manifest_bytes).map_err(StoreError::from)
}

pub fn write_tar_bytes(files: &BTreeMap<String, Vec<u8>>) -> MResult<Vec<u8>> {
    memtrace_bundle::archive::write_tar_bytes(files).map_err(StoreError::from)
}

pub fn read_tar_bytes(raw: &[u8]) -> MResult<BTreeMap<String, Vec<u8>>> {
    memtrace_bundle::archive::read_tar_bytes(raw).map_err(StoreError::from)
}

pub fn decompress_zstd_bounded(raw: &[u8], max_out: u64) -> MResult<Vec<u8>> {
    memtrace_bundle::archive::decompress_zstd_bounded(raw, max_out).map_err(StoreError::from)
}

pub fn compress_zstd(raw: &[u8]) -> MResult<Vec<u8>> {
    memtrace_bundle::archive::compress_zstd(raw).map_err(StoreError::from)
}

pub fn pack_targz_or_tar(files: &BTreeMap<String, Vec<u8>>) -> MResult<Vec<u8>> {
    memtrace_bundle::archive::pack_targz_or_tar(files).map_err(StoreError::from)
}

pub fn write_blob_atomic(blob_dir: &Path, sha_hex: &str, bytes: &[u8]) -> MResult<PathBuf> {
    memtrace_bundle::archive::write_blob_atomic(blob_dir, sha_hex, bytes).map_err(StoreError::from)
}
