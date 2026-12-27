use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use memtrace_core::domain::valid_member_path;

use crate::{PackError, PResult};

pub const DEFAULT_MAX_FILES: usize = 100_000;
pub const DEFAULT_MAX_SINGLE_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

pub fn valid_package_member_path(p: &str) -> bool {
    if valid_member_path(p) {
        return true;
    }
    if p == "mtrace-manifest.json" || p == "checksums.sha256" {
        return true;
    }
    if let Some(rest) = p.strip_prefix("signatures/") {
        return !rest.is_empty() && !rest.contains('/') && rest != "." && rest != ".." && !rest.contains('\\') && !rest.contains(':');
    }
    false
}

pub fn write_dir_package(files: &BTreeMap<String, Vec<u8>>, dir: &Path) -> PResult<()> {
    std::fs::create_dir_all(dir).map_err(|e| PackError::internal(format!("create dir {}: {e}", dir.display())))?;
    for (rel, bytes) in files {
        if !valid_package_member_path(rel) {
            return Err(PackError::business("MT-PKG-PATH-001", format!("unsafe output relative path '{rel}'")));
        }
        let dest = dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PackError::internal(e.to_string()))?;
        }
        std::fs::write(&dest, bytes).map_err(|e| PackError::internal(format!("write {}: {e}", dest.display())))?;
    }
    Ok(())
}

pub fn read_dir_package(dir: &Path, manifest_bytes: &[u8]) -> PResult<BTreeMap<String, Vec<u8>>> {
    let manifest: serde_json::Value = serde_json::from_slice(manifest_bytes)
        .map_err(|e| PackError::invalid_params(format!("manifest JSON invalid: {e}")))?;
    let mut allowed = std::collections::BTreeSet::new();
    allowed.insert("mtrace-manifest.json".to_string());
    allowed.insert("checksums.sha256".to_string());
    for f in manifest.get("files").and_then(|v| v.as_array()).into_iter().flatten() {
        if let Some(p) = f.get("path").and_then(|v| v.as_str()) {
            if !valid_package_member_path(p) {
                return Err(PackError::business("MT-PKG-PATH-001", format!("manifest file path '{p}' violates path safety rule")));
            }
            allowed.insert(p.to_string());
        }
    }
    if let Some(sig_rel) = manifest.pointer("/integrity/signature/detached_signature_path").and_then(|v| v.as_str()) {
        allowed.insert(sig_rel.to_string());
    }

    let canonical_root = dir.canonicalize().map_err(|e| PackError::business("MTX-PKG-NOT-FOUND", format!("package dir not found: {e}")))?;
    let mut out = BTreeMap::new();
    let mut total = 0u64;
    for rel in allowed {
        if !valid_package_member_path(&rel) {
            return Err(PackError::business("MT-PKG-PATH-001", format!("unsafe package path '{rel}'")));
        }
        let p = dir.join(&rel);
        let canon = p.canonicalize().map_err(|e| PackError::business("MTX-PKG-MISSING-FILE", format!("missing file {rel}: {e}")))?;
        if !canon.starts_with(&canonical_root) {
            return Err(PackError::business("MT-PKG-PATH-001", format!("path escapes package root: {rel}")));
        }
        let meta = std::fs::metadata(&canon).map_err(|e| PackError::internal(e.to_string()))?;
        if !meta.is_file() {
            return Err(PackError::invalid_params(format!("package member {rel} is not a regular file")));
        }
        if meta.len() > DEFAULT_MAX_SINGLE_BYTES {
            return Err(PackError::business("MTX-PKG-SIZE", format!("file {rel} exceeds max single file size")));
        }
        total += meta.len();
        if total > DEFAULT_MAX_TOTAL_BYTES {
            return Err(PackError::business("MTX-PKG-SIZE", "package exceeds total uncompressed byte budget"));
        }
        let bytes = std::fs::read(&canon).map_err(|e| PackError::internal(e.to_string()))?;
        out.insert(rel, bytes);
    }
    Ok(out)
}

pub fn write_tar_bytes(files: &BTreeMap<String, Vec<u8>>) -> PResult<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut paths: Vec<&String> = files.keys().collect();
    paths.sort();
    for rel in paths {
        if !valid_package_member_path(rel) {
            return Err(PackError::business("MT-PKG-PATH-001", format!("unsafe tar entry path '{rel}'")));
        }
        let data = &files[rel.as_str()];
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("").map_err(|e| PackError::internal(e.to_string()))?;
        header.set_groupname("").map_err(|e| PackError::internal(e.to_string()))?;
        header.set_path(rel.as_str()).map_err(|e| PackError::internal(e.to_string()))?;
        header.set_cksum();
        builder.append(&header, data.as_slice()).map_err(|e| PackError::internal(format!("tar append {rel}: {e}")))?;
    }
    builder.finish().map_err(|e| PackError::internal(e.to_string()))?;
    let cursor = builder.into_inner().map_err(|e| PackError::internal(e.to_string()))?;
    Ok(cursor)
}

pub fn read_tar_bytes(raw: &[u8]) -> PResult<BTreeMap<String, Vec<u8>>> {
    read_tar_from_reader(std::io::Cursor::new(raw))
}

pub fn read_tar_from_reader<R: std::io::Read>(reader: R) -> PResult<BTreeMap<String, Vec<u8>>> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|e| PackError::business("MTX-PKG-TAR", format!("invalid tar archive: {e}")))?;
    let mut out = BTreeMap::new();
    let mut total = 0u64;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| PackError::business("MTX-PKG-TAR", format!("tar entry error: {e}")))?;
        let et = entry.header().entry_type();
        if et.is_dir() {
            continue;
        }
        if !et.is_file() {
            return Err(PackError::business("MTX-PKG-TAR-UNSAFE", "tar contains non-regular entry (symlink/hardlink/device rejected)"));
        }
        let p = entry.path().map_err(|e| PackError::business("MTX-PKG-TAR", e.to_string()))?;
        let rel = p.to_string_lossy().replace('\\', "/");
        if !valid_package_member_path(&rel) {
            return Err(PackError::business("MT-PKG-PATH-001", format!("tar entry path '{rel}' violates path safety")));
        }
        if out.contains_key(&rel) {
            return Err(PackError::invalid_params(format!("duplicate tar entry '{rel}'")));
        }
        if entry.size() > DEFAULT_MAX_SINGLE_BYTES {
            return Err(PackError::business("MTX-PKG-SIZE", format!("tar entry {rel} exceeds single file cap")));
        }
        let mut buf = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
        entry.by_ref().take(DEFAULT_MAX_SINGLE_BYTES + 1).read_to_end(&mut buf)
            .map_err(|e| PackError::business("MTX-PKG-TAR", format!("read tar entry {rel}: {e}")))?;
        if buf.len() as u64 > DEFAULT_MAX_SINGLE_BYTES {
            return Err(PackError::business("MTX-PKG-SIZE", format!("tar entry {rel} exceeded cap while reading")));
        }
        total += buf.len() as u64;
        if total > DEFAULT_MAX_TOTAL_BYTES {
            return Err(PackError::business("MTX-PKG-SIZE", "tar uncompressed total exceeds budget"));
        }
        out.insert(rel, buf);
        if out.len() > DEFAULT_MAX_FILES {
            return Err(PackError::business("MTX-PKG-SIZE", "too many entries in package"));
        }
    }
    Ok(out)
}

pub fn is_age_encrypted(raw: &[u8]) -> bool {
    raw.starts_with(b"age-encryption.org/")
}

pub fn is_zstd(raw: &[u8]) -> bool {
    raw.len() >= 4 && raw[0..4] == [0x28, 0xB5, 0x2F, 0xFD]
}

pub fn decompress_zstd_bounded(raw: &[u8], max_out: u64) -> PResult<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(std::io::Cursor::new(raw))
        .map_err(|e| PackError::invalid_params(format!("zstd init error: {e}")))?;
    let mut limited = decoder.take(max_out + 1);
    let mut out = Vec::new();
    limited.read_to_end(&mut out).map_err(|e| PackError::business("MTX-PKG-SIZE", format!("zstd read error: {e}")))?;
    if out.len() as u64 > max_out {
        return Err(PackError::business("MTX-PKG-SIZE", "zstd uncompressed size exceeds budget"));
    }
    Ok(out)
}

pub fn compress_zstd(raw: &[u8]) -> PResult<Vec<u8>> {
    zstd::stream::encode_all(std::io::Cursor::new(raw), 3)
        .map_err(|e| PackError::internal(format!("zstd encode error: {e}")))
}

pub fn pack_targz_or_tar(files: &BTreeMap<String, Vec<u8>>) -> PResult<Vec<u8>> {
    write_tar_bytes(files)
}

pub fn write_blob_atomic(blob_dir: &Path, sha_hex: &str, bytes: &[u8]) -> PResult<PathBuf> {
    let dir = blob_dir.join("blobs/sha256");
    std::fs::create_dir_all(&dir).map_err(|e| PackError::internal(e.to_string()))?;
    let dest = dir.join(sha_hex);
    if dest.exists() {
        return Ok(dest);
    }
    let tmp = dir.join(format!("{sha_hex}.tmp-{}", uuid::Uuid::new_v4().simple()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| PackError::internal(e.to_string()))?;
        f.write_all(bytes).map_err(|e| PackError::internal(e.to_string()))?;
        f.sync_all().map_err(|e| PackError::internal(e.to_string()))?;
    }
    match std::fs::rename(&tmp, &dest) {
        Ok(()) => Ok(dest),
        Err(_) if dest.exists() => {
            let _ = std::fs::remove_file(&tmp);
            Ok(dest)
        }
        Err(e) => Err(PackError::internal(e.to_string())),
    }
}
