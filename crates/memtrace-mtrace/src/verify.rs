use std::collections::BTreeMap;

use crate::{MResult, StoreError};

pub use memtrace_bundle::verify::{TrustPolicy, VerifiedPackage, SUPPORTED_REQUIRED_FEATURES};

pub fn verify_package_files(files: BTreeMap<String, Vec<u8>>, trust: &TrustPolicy) -> MResult<VerifiedPackage> {
    memtrace_bundle::verify::verify_package_files(files, trust).map_err(StoreError::from)
}

pub fn verify_package_files_arc(files: std::sync::Arc<std::collections::BTreeMap<String, Vec<u8>>>, trust: &TrustPolicy) -> MResult<VerifiedPackage> {
    memtrace_bundle::verify::verify_package_files_arc(files, trust).map_err(StoreError::from)
}
