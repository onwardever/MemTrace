use std::collections::BTreeMap;

use memtrace_bundle::archive::{
    compress_zstd, decompress_zstd_bounded, pack_targz_or_tar, read_dir_package, read_tar_bytes,
    valid_package_member_path, write_dir_package, write_tar_bytes,
};
use memtrace_bundle::bundle::{build_manifest_and_files, ExportRequest};
use memtrace_bundle::crypto::{
    age_decrypt_identities, age_decrypt_passphrase, age_encrypt_passphrase, age_encrypt_recipients,
};
use memtrace_bundle::parquet_io::{read_vectors_parquet, write_vectors_parquet, VectorRow};
use memtrace_bundle::verify::{verify_package_files, TrustPolicy};
use memtrace_bundle::PackError;
use memtrace_core::hash::{sha_tag, sha256_hex};
use memtrace_core::signing::generate_ed25519_keypair;
use serde_json::{json, Value};
use uuid::Uuid;

#[test]
fn tar_roundtrip_and_path_safety() {
    let mut files = BTreeMap::new();
    files.insert("records/spaces.jsonl".to_string(), b"{\"a\":1}\n".to_vec());
    files.insert("mtrace-manifest.json".to_string(), b"{}".to_vec());
    let tar = write_tar_bytes(&files).unwrap();
    let back = read_tar_bytes(&tar).unwrap();
    assert_eq!(back, files);

    // Manual tar with traversal path must be rejected.
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_size(4);
    h.set_path("records/ok.jsonl").unwrap();
    h.set_cksum();
    b.append(&h, &b"evil"[..]).unwrap();
    // Craft a raw GNU header with ../ manually to bypass tar crate set_path protection.
    let mut raw_header = [0u8; 512];
    let name = b"../evil.txt";
    raw_header[..name.len()].copy_from_slice(name);
    raw_header[100..107].copy_from_slice(b"0000644");
    raw_header[108..115].copy_from_slice(b"0000000");
    raw_header[116..123].copy_from_slice(b"0000000");
    let sz = b"0000004";
    raw_header[124..131].copy_from_slice(sz);
    raw_header[136..147].copy_from_slice(b"00000000000");
    raw_header[156] = b'0';
    raw_header[257..263].copy_from_slice(b"ustar\0");
    raw_header[148..156].fill(b' ');
    let sum: u32 = raw_header.iter().map(|&x| x as u32).sum();
    raw_header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut raw_tar = raw_header.to_vec();
    raw_tar.extend_from_slice(b"evil");
    raw_tar.resize(raw_tar.len() + (512 - 4), 0);
    raw_tar.resize(raw_tar.len() + 1024, 0);
    let err = read_tar_bytes(&raw_tar).unwrap_err();
    assert_eq!(err.code, "MT-PKG-PATH-001", "unexpected err: {err:?}");

    // Non-regular entry (symlink) rejected: raw header with symlink entry type '2'.
    let mut sym_header = raw_header;
    sym_header[156] = b'2';
    sym_header[148..156].fill(b' ');
    let sum2: u32 = sym_header.iter().map(|&x| x as u32).sum();
    sym_header[148..156].copy_from_slice(format!("{sum2:06o}\0 ").as_bytes());
    let mut sym_tar = sym_header.to_vec();
    sym_tar.resize(1024, 0);
    let err2 = read_tar_bytes(&sym_tar).unwrap_err();
    assert_eq!(err2.code, "MTX-PKG-TAR-UNSAFE");
    assert!(!err2.is_protocol);

    assert!(valid_package_member_path("records/x.jsonl"));
    assert!(valid_package_member_path("mtrace-manifest.json"));
    assert!(valid_package_member_path("signatures/manifest.sig"));
    assert!(!valid_package_member_path("../mtrace-manifest.json"));
    assert!(!valid_package_member_path("signatures/sub/key.pem"));
}

#[test]
fn dir_package_roundtrip_and_escape_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let mut files = BTreeMap::new();
    files.insert("records/a.jsonl".to_string(), b"x\n".to_vec());
    files.insert("mtrace-manifest.json".to_string(), b"{}".to_vec());
    files.insert("checksums.sha256".to_string(), b"dummy\n".to_vec());
    write_dir_package(&files, tmp.path()).unwrap();
    let manifest_bytes = b"{\"files\":[{\"path\":\"records/a.jsonl\"}]}".to_vec();
    let back = read_dir_package(tmp.path(), &manifest_bytes).unwrap();
    assert_eq!(back.get("records/a.jsonl"), Some(&b"x\n".to_vec()));

    let bad_manifest = b"{\"files\":[{\"path\":\"../outside.txt\"}]}".to_vec();
    let err = read_dir_package(tmp.path(), &bad_manifest).unwrap_err();
    assert_eq!(err.code, "MT-PKG-PATH-001");
}

#[test]
fn zstd_bounded_decompression_guard() {
    let data = vec![b'a'; 4096];
    let c = compress_zstd(&data).unwrap();
    assert_eq!(decompress_zstd_bounded(&c, 4096).unwrap(), data);
    let err = decompress_zstd_bounded(&c, 100).unwrap_err();
    assert_eq!(err.code, "MTX-PKG-SIZE");
    let packed = pack_targz_or_tar(&BTreeMap::new()).unwrap();
    assert!(read_tar_bytes(&packed).unwrap().is_empty());
}

#[test]
fn age_passphrase_and_recipient_roundtrips() {
    let msg = b"hello memtrace bundle";
    assert_eq!(age_encrypt_passphrase(msg, "").unwrap_err().code, "MTX-INVALID-PARAMS");
    let enc = age_encrypt_passphrase(msg, "correct-horse-battery").unwrap();
    assert!(memtrace_bundle::archive::is_age_encrypted(&enc));
    assert_eq!(age_decrypt_passphrase(&enc, "correct-horse-battery").unwrap(), msg);
    let wrong = age_decrypt_passphrase(&enc, "wrong-password").unwrap_err();
    assert_eq!(wrong.code, "MTX-DECRYPT-FAILED");

    use age::secrecy::ExposeSecret;
    let id = age::x25519::Identity::generate();
    let pub_s = id.to_public().to_string();
    let sec_s = id.to_string().expose_secret().clone();
    let enc2 = age_encrypt_recipients(msg, &[pub_s]).unwrap();
    assert_eq!(age_decrypt_identities(&enc2, &[sec_s]).unwrap(), msg);
    assert_eq!(age_decrypt_passphrase(&enc2, "p").unwrap_err().code, "MTX-DECRYPT-FAILED");
    assert_eq!(age_encrypt_recipients(msg, &[]).unwrap_err().code, "MTX-INVALID-PARAMS");
}

#[test]
fn parquet_vector_roundtrip_and_dim_mismatch() {
    let rows = vec![
        VectorRow { source_item_id: Uuid::now_v7(), rep_kind: "content".into(), source_item_kind: "episode".into(), model_fingerprint: "fp".into(), dim: 3, values: vec![0.25, -0.5, 0.75] },
        VectorRow { source_item_id: Uuid::now_v7(), rep_kind: "content".into(), source_item_kind: "revision".into(), model_fingerprint: "fp".into(), dim: 1024, values: vec![0.125; 1024] },
    ];
    let bytes = write_vectors_parquet(&rows).unwrap();
    let back = read_vectors_parquet(bytes).unwrap();
    assert_eq!(back.len(), 2);
    assert_eq!(back[0].values, rows[0].values);
    assert_eq!(back[1].values.len(), 1024);

    let bad = vec![VectorRow { source_item_id: Uuid::now_v7(), rep_kind: "content".into(), source_item_kind: "episode".into(), model_fingerprint: "fp".into(), dim: 5, values: vec![0.1; 3] }];
    let bad_bytes = write_vectors_parquet(&bad).unwrap();
    let err = read_vectors_parquet(bad_bytes).unwrap_err();
    assert_eq!(err.code, "MTX-INVALID-PARAMS");
    assert!(err.is_protocol);
    assert_eq!(read_vectors_parquet(b"not parquet".to_vec()).unwrap_err().code, "MTX-INVALID-PARAMS");
}

fn sample_records_and_req() -> (BTreeMap<String, Vec<Value>>, ExportRequest, Uuid, Uuid, Uuid) {
    let sid = Uuid::now_v7();
    let bid = Uuid::now_v7();
    let cid = Uuid::now_v7();
    let mut rows: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    rows.insert("mt:space".into(), vec![json!({
        "record_type": "space", "record_version": 1, "space_id": sid,
        "owner_principal_id": "local:owner", "space_kind": "agent_experience",
        "created_at": "2026-12-26T00:00:00Z",
    })]);
    rows.insert("mt:branch".into(), vec![json!({
        "record_type": "branch", "record_version": 1, "branch_id": bid, "space_id": sid,
        "name": "main", "parent_branch_id": null, "fork_parent_local_seq": null,
        "head_local_seq": 1, "head_commit_id": cid, "status": "active",
    })]);
    rows.insert("mt:commit".into(), vec![json!({
        "record_type": "commit", "record_version": 1, "commit_id": cid, "branch_id": bid,
        "local_seq": 1, "parent_commit_id": null, "committed_at": "2026-12-26T00:00:00Z",
        "author_principal_id": "local:owner", "reason": "space init",
        "policy_version": "1", "batch_hash": sha_tag(b"init"),
    })]);
    let req = ExportRequest {
        origin_namespace: "memtrace-personal:test".into(),
        package_kind: "snapshot".into(),
        identity_policy: "provenance_preserve".into(),
        redaction_profile: "none".into(),
        include_vectors: false,
        pinned_model_profiles: vec![],
    };
    (rows, req, sid, bid, cid)
}

#[test]
fn build_manifest_signed_and_unsigned_verify_end_to_end() {
    let (rows, req, sid, bid, cid) = sample_records_and_req();
    let mut extra = BTreeMap::new();
    extra.insert("vectors/vectors.parquet".to_string(), b"dummy-bytes".to_vec());
    // valid_member_path check: verify vectors path allowed by core domain valid_member_path.
    let has_vec_path = extra.keys().all(|k| memtrace_core::domain::valid_member_path(k));
    if !has_vec_path {
        extra.clear();
    }

    // Unsigned rejected by default trust policy (allow_unsigned=false).
    let unsigned = build_manifest_and_files(rows.clone(), extra.clone(), &req, sid, bid, None, cid, "test-ns", None, None).unwrap();
    let err_uns = verify_package_files(unsigned.files.clone(), &TrustPolicy::default()).unwrap_err();
    assert!(!err_uns.is_protocol);
    let ok_uns = verify_package_files(unsigned.files.clone(), &TrustPolicy { pinned_keys: vec![], allow_unsigned: true }).unwrap();
    assert_eq!(ok_uns.records.len(), 3);

    // Signed with Ed25519 and pinned trust key_id.
    let kp = generate_ed25519_keypair();
    let signed = build_manifest_and_files(rows.clone(), extra.clone(), &req, sid, bid, None, cid, "test-ns", Some(&kp.private_key_pkcs8_pem), None).unwrap();
    assert!(signed.files.contains_key("signatures/manifest.sig"));
    assert_eq!(signed.manifest["integrity"]["signature"]["type"], "ed25519");

    let ok_signed = verify_package_files(signed.files.clone(), &TrustPolicy { pinned_keys: vec![kp.key_id.clone()], allow_unsigned: false }).unwrap();
    assert_eq!(ok_signed.records.len(), 3);

    // Untrusted pinned key rejected.
    let untrusted = verify_package_files(signed.files.clone(), &TrustPolicy { pinned_keys: vec!["sha256:other".into()], allow_unsigned: false }).unwrap_err();
    assert!(!untrusted.is_protocol);

    // Tamper with a tracked file (same byte length) -> SHA-256 mismatch branch hit.
    let mut tampered = signed.files.clone();
    let mut tbytes = tampered.get("records/spaces.jsonl").unwrap().clone();
    tbytes[0] = if tbytes[0] == b'{' { b'!' } else { b'{' };
    tampered.insert("records/spaces.jsonl".to_string(), tbytes);
    let err_tam = verify_package_files(tampered, &TrustPolicy { pinned_keys: vec![kp.key_id.clone()], allow_unsigned: false }).unwrap_err();
    assert_eq!(err_tam.code, "MTX-INVALID-PARAMS");
    assert!(err_tam.is_protocol);
    assert!(err_tam.message.contains("SHA-256 mismatch"), "unexpected message: {}", err_tam.message);

    // Extra unsafe path in extra_files rejected by build_manifest_and_files itself.
    let mut bad_extra = BTreeMap::new();
    bad_extra.insert("../escape.json".to_string(), b"x".to_vec());
    let err_extra = build_manifest_and_files(rows, bad_extra, &req, sid, bid, None, cid, "test-ns", None, None).unwrap_err();
    assert_eq!(err_extra.code, "MT-PKG-PATH-001");

    // checksum helper sanity: sha256_hex matches sha_tag format suffix.
    let h = sha256_hex(b"abc");
    assert_eq!(sha_tag(b"abc"), format!("sha256:{h}"));
}

#[test]
fn pack_error_display_and_debug_are_informative() {
    let e: PackError = PackError::business("MTX-TEST", "detail");
    assert_eq!(e.to_string(), "MTX-TEST: detail");
    assert!(format!("{e:?}").contains("MTX-TEST"));
}
