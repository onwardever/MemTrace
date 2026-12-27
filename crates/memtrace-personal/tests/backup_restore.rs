use memtrace_personal::backup::{
    create_online_snapshot, export_markdown_readable, list_online_backups, restore_check_sync,
    restore_from_backup_sync,
};
use memtrace_personal::PersonalEngine;
use serde_json::{json, Value};
use tempfile::TempDir;

async fn remember_many(engine: &PersonalEngine, prefix: &str, n: usize) {
    let auth = memtrace_personal::auth::PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    for i in 0..n {
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "episode", "content": format!("{prefix} 第 {i} 条记录 starbridge-{i:03}")
        })).await.unwrap();
    }
}

async fn total_episode_count(engine: &PersonalEngine) -> i64 {
    engine.db().read(|c| {
        Ok(c.query_row("SELECT COUNT(*) FROM episodes", [], |r| r.get::<_, i64>(0)).unwrap())
    }).await.unwrap()
}

#[tokio::test]
async fn online_snapshots_during_writes_and_rotation_keep_only_manual_files() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    remember_many(&engine, "初始记忆", 30).await;

    engine.papi_update_settings(&json!({"backup_keep_count": 3})).await.unwrap();

    // Concurrent snapshot creation while writer handles concurrent remember calls.
    let e2 = engine.clone();
    let writer_task = tokio::spawn(async move {
        remember_many(&e2, "并发写入", 40).await;
    });
    for _ in 0..5 {
        let snap = create_online_snapshot(&engine).await.unwrap();
        assert_eq!(snap["snapshot"]["quick_check"], "ok");
    }
    writer_task.await.unwrap();

    let listed = list_online_backups(&engine).await.unwrap();
    let manual_count = listed["backups"].as_array().unwrap().iter().filter(|b| b["kind"] == "snapshot").count();
    assert_eq!(manual_count, 3, "manual snapshots rotated to keep_count=3: {listed}");

    // Ensure pre-migrate / pre-restore style files are never rotated out.
    let paths_dir = tmp.path().join("backups");
    let safety_copy = paths_dir.join("pre-migrate-manual-safety.db");
    let snap_name = listed["backups"].as_array().unwrap().iter().find(|b| b["kind"] == "snapshot").unwrap()["file_name"].as_str().unwrap().to_string();
    std::fs::copy(paths_dir.join(&snap_name), &safety_copy).unwrap();
    for _ in 0..3 {
        create_online_snapshot(&engine).await.unwrap();
    }
    assert!(safety_copy.exists(), "non-backup- prefixed safety backup must not be auto-deleted");

    // Every surviving snapshot passes independent restore-check.
    let listed2 = list_online_backups(&engine).await.unwrap();
    for b in listed2["backups"].as_array().unwrap() {
        let p = paths_dir.join(b["file_name"].as_str().unwrap());
        let chk = restore_check_sync(&p).unwrap();
        assert_eq!(chk["ok"], true, "snapshot restore-check failed: {chk}");
        assert!(chk["trigger_count"].as_i64().unwrap() >= 12);
    }

    // Corrupted DB copy fails restore-check (either Err or ok=false) and never alters source.
    let corrupt_path = tmp.path().join("corrupt-copy.db");
    let fresh_snap_name = listed2["backups"].as_array().unwrap().iter().find(|b| b["kind"] == "snapshot").unwrap()["file_name"].as_str().unwrap().to_string();
    let mut bytes = std::fs::read(paths_dir.join(&fresh_snap_name)).unwrap();
    let start = 4096.min(bytes.len().saturating_sub(512));
    for i in start..(start + 512).min(bytes.len()) {
        bytes[i] = 0xFF;
    }
    std::fs::write(&corrupt_path, &bytes).unwrap();
    let bad_ok = match restore_check_sync(&corrupt_path) {
        Ok(v) => v["ok"].as_bool().unwrap_or(false),
        Err(_) => false,
    };
    assert!(!bad_ok, "corrupted database page must fail restore-check");

    assert!(total_episode_count(&engine).await >= 70, "live DB writes continued uninterrupted through snapshots");
}

#[tokio::test]
async fn restore_blocks_while_process_handles_open_and_restores_snapshot_after_drop() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();

    let e1 = PersonalEngine::open(&root, false).await.unwrap();
    remember_many(&e1, "快照前基线", 10).await;
    let snap = create_online_snapshot(&e1).await.unwrap();
    let snap_path = tmp.path().join("backups").join(snap["snapshot"]["file_name"].as_str().unwrap());

    remember_many(&e1, "快照后新增", 5).await;
    let count_before_restore = total_episode_count(&e1).await;

    // While e1 open -> exclusive lock refused with MTX-DATABASE-IN-USE.
    let e_inuse = restore_from_backup_sync(&root, &snap_path).unwrap_err();
    assert_eq!(e_inuse.code, "MTX-DATABASE-IN-USE", "restore must refuse while handle open: {e_inuse}");
    assert_eq!(total_episode_count(&e1).await, count_before_restore);

    // A second DbHandle (simulating a concurrent stdio MCP process) ALSO holds shared lock and coexists fine.
    let e2 = PersonalEngine::open(&root, false).await.unwrap();
    assert_eq!(total_episode_count(&e2).await, count_before_restore);
    e2.db().barrier().await.unwrap();
    drop(e2);
    assert_eq!(restore_from_backup_sync(&root, &snap_path).unwrap_err().code, "MTX-DATABASE-IN-USE", "still in use by e1 after e2 dropped");

    e1.db().barrier().await.unwrap();
    drop(e1);

    // Now exclusive lock obtainable -> restore replaces memory.db and saves pre-restore snapshot.
    let rep = restore_from_backup_sync(&root, &snap_path).unwrap();
    assert_eq!(rep["status"], "restored");
    assert_eq!(rep["integrity_check"], "ok");
    let pre_backup = rep["pre_restore_backup"].as_str().expect("pre-restore backup path saved");
    assert!(std::path::Path::new(pre_backup).exists());
    let pre_chk = restore_check_sync(std::path::Path::new(pre_backup)).unwrap();
    assert_eq!(pre_chk["ok"], true);

    // Reopen engine and verify pre-snapshot baseline restored (post-snapshot additions gone, pre-restore backup retains them).
    let reopened = PersonalEngine::open(&root, false).await.unwrap();
    let c_after = total_episode_count(&reopened).await;
    assert_eq!(c_after, 10, "restored DB has exact 10 baseline episodes: got {c_after}");

    // Restore from the pre-restore backup brings back the post-snapshot state (reversible rehearsal).
    reopened.db().barrier().await.unwrap();
    drop(reopened);
    let rep2 = restore_from_backup_sync(&root, std::path::Path::new(pre_backup)).unwrap();
    assert_eq!(rep2["status"], "restored");
}

#[tokio::test]
async fn markdown_readable_export_has_frontmatter_index_jsonl_and_no_erased_secrets() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = memtrace_personal::auth::PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "episode", "content": "Obsidian 可读导出测试：星桥项目周一复盘结论 [重要]"
    })).await.unwrap();
    let secret = "隐藏密钥暗号QWER-987654";
    let r = engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "content": format!("临时便签包含 {secret} 立即焚毁")})).await.unwrap();
    let ep_id = r["episode_id"].as_str().unwrap().to_string();
    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "episode", "item_id": ep_id, "mode": "erase", "reason": "测试擦除"
    })).await.unwrap();

    let rep = export_markdown_readable(&engine).await.unwrap();
    assert_eq!(rep["status"], "completed");
    assert_eq!(rep["non_erased_count"], 1);
    assert_eq!(rep["tombstone_count"], 1);

    let dir = std::path::PathBuf::from(rep["export_dir"].as_str().unwrap());
    let index_md = std::fs::read_to_string(dir.join("index.md")).unwrap();
    assert!(index_md.contains("按月浏览"), "index has monthly section");
    assert!(index_md.contains("](episodes/"), "index links to episode markdown files");

    let mut found_body_md = false;
    let mut found_tombstone_md = false;
    for entry in walk_files(&dir) {
        let txt = String::from_utf8(std::fs::read(&entry).unwrap()).unwrap();
        assert_eq!(txt.matches(secret).count(), 0, "secret leaked in {}", entry.display());
        if entry.to_string_lossy().contains("/episodes/") || entry.to_string_lossy().contains("\\episodes\\") {
            assert!(txt.starts_with("---\n"), "frontmatter delimiter at top");
            assert!(txt.contains("erased: false"));
            assert!(txt.contains("Obsidian 可读导出测试：星桥项目周一复盘结论"));
            found_body_md = true;
        }
        if entry.to_string_lossy().contains("tombstones") {
            assert!(txt.contains("erased: true"));
            assert!(txt.contains("不可逆墓碑"));
            assert!(!txt.contains("content_sha256"));
            found_tombstone_md = true;
        }
    }
    assert!(found_body_md && found_tombstone_md);

    let jsonl = std::fs::read_to_string(dir.join("episodes.jsonl")).unwrap();
    let rows: Vec<Value> = jsonl.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r["erased"] == true));

    // Tar archive contains the exact same files.
    let tar_path = dir.parent().unwrap().join(rep["archive_name"].as_str().unwrap());
    let tar_bytes = std::fs::read(tar_path).unwrap();
    let tar_files = read_plain_tar(&tar_bytes);
    assert!(tar_files.contains_key("index.md"));
    assert!(tar_files.contains_key("episodes.jsonl"));
    for b in tar_files.values() {
        assert_eq!(String::from_utf8_lossy(b).matches(secret).count(), 0);
    }
}

fn walk_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk_files(&p));
        } else if p.is_file() {
            out.push(p);
        }
    }
    out
}

fn read_plain_tar(raw: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut ar = tar::Archive::new(std::io::Cursor::new(raw));
    let mut out = std::collections::BTreeMap::new();
    for e in ar.entries().unwrap() {
        let mut e = e.unwrap();
        if !e.header().entry_type().is_file() { continue; }
        let p = e.path().unwrap().to_string_lossy().to_string();
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut e, &mut b).unwrap();
        out.insert(p, b);
    }
    out
}
