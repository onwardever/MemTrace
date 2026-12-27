use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};


use crate::db::{
    acquire_exclusive_session_lock, meta_get, now_micros, online_snapshot, open_ro_conn, open_rw_conn,
    to_micros_str, DbPaths,
};
use crate::ddl::SCHEMA_VERSION;
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};

pub const DEFAULT_BACKUP_KEEP: i64 = 5;

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

pub fn backup_keep_count_from_conn(conn: &Connection) -> i64 {
    meta_get(conn, "backup_keep_count").ok().flatten()
        .and_then(|s| s.parse::<i64>().ok())
        .map(|v| v.clamp(1, 50))
        .unwrap_or(DEFAULT_BACKUP_KEEP)
}

fn kind_of_backup_name(name: &str) -> &'static str {
    if name.starts_with("backup-") { "snapshot" }
    else if name.starts_with("pre-migrate-") { "pre_migrate" }
    else if name.starts_with("pre-restore-") { "pre_restore" }
    else { "other" }
}

fn list_backups_dir(paths: &DbPaths, _keep_count: i64) -> Vec<serde_json::Value> {
    let mut rows: Vec<(std::time::SystemTime, String, u64, String)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&paths.backups_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".db") || name.contains('/') || name.contains('\\') {
                continue;
            }
            let meta = match std::fs::metadata(&p) { Ok(m) => m, Err(_) => continue };
            let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            rows.push((mtime, name, meta.len(), p.display().to_string()));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    rows.into_iter().map(|(mt, name, size, full)| {
        let dt: DateTime<Utc> = mt.into();
        serde_json::json!({
            "file_name": name, "path": full, "size_bytes": size,
            "modified_at": to_micros_str(dt), "kind": kind_of_backup_name(&name),
            "quick_check": "not_run_listing",
        })
    }).collect()
}

pub async fn create_online_snapshot(engine: &PersonalEngine) -> LocalResult<serde_json::Value> {
    engine.db().barrier().await?;
    let root = engine.root_dir().to_path_buf();
    let (paths, keep_count) = {
        let p = DbPaths::from_root(&root);
        let k = engine.db().read(|c| Ok(backup_keep_count_from_conn(c))).await?;
        (p, k)
    };
    std::fs::create_dir_all(&paths.backups_dir)?;

    let stamp = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..4];
    let file_name = format!("backup-{stamp}-{suffix}.db");
    let dest = paths.backups_dir.join(&file_name);
    let src_db = paths.db_path.clone();
    let dest_c = dest.clone();

    let size = tokio::task::spawn_blocking(move || -> LocalResult<u64> {
        let src = open_ro_conn(&src_db)?;
        online_snapshot(&src, &dest_c)
    }).await.map_err(|e| PersonalError::internal(format!("snapshot task join failed: {e}")))??;

    crate::mtrace_export::set_restrictive_file_perms(&dest);
    let quick = tokio::task::spawn_blocking({
        let dest_q = dest.clone();
        move || -> LocalResult<String> {
            let c = open_ro_conn(&dest_q)?;
            let q: String = c.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            Ok(q)
        }
    }).await.map_err(|e| PersonalError::internal(e.to_string()))??;

    if quick != "ok" {
        let _ = std::fs::remove_file(&dest);
        return Err(PersonalError::business("MTX-BACKUP-FAILED", format!("new snapshot failed quick_check: {quick}")));
    }

    // Rotate only manual `backup-*.db` snapshots (never touch pre-migrate or pre-restore safety backups).
    let rotated = rotate_manual_snapshots(&paths.backups_dir, keep_count);

    let backups = list_backups_dir(&paths, keep_count);
    let created_at = now_micros();
    Ok(serde_json::json!({
        "status": "completed",
        "snapshot": {
            "file_name": file_name, "size_bytes": size, "quick_check": quick,
            "created_at": created_at, "kind": "snapshot",
        },
        "keep_count": keep_count,
        "rotated_removed": rotated,
        "backups": backups,
        "note": "这是通过 SQLite Online Backup API 生成的一致性单文件快照。请勿在运行时直接用资源管理器复制 memory.db 或 -wal 文件。",
    }))
}

fn rotate_manual_snapshots(backups_dir: &Path, keep_count: i64) -> usize {
    let mut manual: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(backups_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("backup-") && name.ends_with(".db") && e.path().is_file() {
                let mt = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                manual.push((mt, e.path()));
            }
        }
    }
    manual.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let keep = keep_count.max(1) as usize;
    let mut removed = 0usize;
    for (_, p) in manual.into_iter().skip(keep) {
        if std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub async fn list_online_backups(engine: &PersonalEngine) -> LocalResult<serde_json::Value> {
    let root = engine.root_dir().to_path_buf();
    let (paths, keep) = {
        let p = DbPaths::from_root(&root);
        let k = engine.db().read(|c| Ok(backup_keep_count_from_conn(c))).await?;
        (p, k)
    };
    Ok(serde_json::json!({"backups": list_backups_dir(&paths, keep), "keep_count": keep}))
}

pub fn validate_backup_basename(name: &str) -> LocalResult<()> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") || !name.ends_with(".db") {
        return Err(PersonalError::invalid_params(format!("invalid backup file_name '{name}' (expected plain .db basename)")));
    }
    Ok(())
}

pub fn restore_check_sync(path: &Path) -> LocalResult<serde_json::Value> {
    let meta = std::fs::metadata(path).map_err(|e| PersonalError::invalid_params(format!("backup file {} not found: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(PersonalError::invalid_params(format!("{} is not a regular file", path.display())));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| PersonalError::business("MTX-RESTORE-INVALID-BACKUP", format!("cannot open SQLite backup file read-only: {e}")))?;
    conn.execute_batch("PRAGMA query_only=ON; PRAGMA busy_timeout=3000;")?;

    let ic_rows: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA integrity_check")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out
    };
    let integrity_ok = ic_rows.len() == 1 && ic_rows[0] == "ok";
    let integrity_summary = if integrity_ok { "ok".to_string() } else { ic_rows.iter().take(5).cloned().collect::<Vec<_>>().join("; ") };

    let fk_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check LIMIT 1000", [], |r| r.get(0)).unwrap_or(-1);
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap_or(0);
    let sqlite_ver: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).unwrap_or_default();
    let triggers: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE 'trg_%'", [], |r| r.get(0)).unwrap_or(0);

    let mut counts = serde_json::Map::new();
    for (t, q) in [
        ("spaces", "SELECT COUNT(*) FROM spaces"),
        ("branches", "SELECT COUNT(*) FROM branches"),
        ("episodes", "SELECT COUNT(*) FROM episodes"),
        ("non_erased_episodes", "SELECT COUNT(*) FROM episodes WHERE erased_at IS NULL"),
        ("assertion_revisions", "SELECT COUNT(*) FROM assertion_revisions"),
        ("evidence_links", "SELECT COUNT(*) FROM evidence_links"),
        ("procedure_versions", "SELECT COUNT(*) FROM procedure_versions"),
        ("embeddings", "SELECT COUNT(*) FROM embeddings"),
        ("space_commits", "SELECT COUNT(*) FROM space_commits"),
    ] {
        let n: i64 = conn.query_row(q, [], |r| r.get(0)).unwrap_or(0);
        counts.insert(t.to_string(), serde_json::json!(n));
    }

    let version_ok = user_version == i64::from(SCHEMA_VERSION);
    let ok = integrity_ok && fk_cnt == 0 && version_ok && triggers >= 12;

    Ok(serde_json::json!({
        "path": path.display().to_string(),
        "ok": ok,
        "integrity_check": integrity_summary,
        "foreign_key_violations": fk_cnt,
        "user_version": user_version,
        "expected_user_version": SCHEMA_VERSION,
        "sqlite_version": sqlite_ver,
        "trigger_count": triggers,
        "counts": serde_json::Value::Object(counts),
        "checked_at": now_micros(),
    }))
}

pub fn restore_from_backup_sync(root_dir: &Path, from_backup: &Path) -> LocalResult<serde_json::Value> {
    let paths = DbPaths::from_root(root_dir);
    if !paths.root.is_dir() {
        return Err(PersonalError::invalid_params(format!("data directory {} does not exist", paths.root.display())));
    }

    // 1. Exclusive session lock: refuses if any serve/mcp process still has the DB open.
    let _exclusive_guard = acquire_exclusive_session_lock(&paths.db_path)?;

    // 2. Validate candidate backup BEFORE touching current DB.
    let check = restore_check_sync(from_backup)?;
    if check["ok"].as_bool() != Some(true) {
        return Err(PersonalError::business("MTX-RESTORE-INVALID-BACKUP", format!("backup failed pre-restore checks: {check}")));
    }

    std::fs::create_dir_all(&paths.backups_dir)?;
    let stamp = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let mut pre_backup_path = paths.backups_dir.join(format!("pre-restore-{stamp}.db"));
    if pre_backup_path.exists() {
        pre_backup_path = paths.backups_dir.join(format!("pre-restore-{stamp}-{}.db", &uuid::Uuid::new_v4().simple().to_string()[..4]));
    }

    // 3. Snapshot current DB first into pre-restore backup (if current DB exists).
    if paths.db_path.is_file() {
        let cur_conn = open_ro_conn(&paths.db_path)?;
        online_snapshot(&cur_conn, &pre_backup_path)?;
        drop(cur_conn);
        let pre_qc = open_ro_conn(&pre_backup_path).and_then(|c| Ok(c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))?))?;
        if pre_qc != "ok" {
            return Err(PersonalError::business("MTX-RESTORE-ABORTED", format!("pre-restore safety snapshot failed quick_check ({pre_qc}); original DB left untouched")));
        }
        crate::mtrace_export::set_restrictive_file_perms(&pre_backup_path);
    }

    // 4. Copy candidate to sibling temp file then atomically rename over memory.db.
    let tmp_copy = paths.root.join(format!(".memory.db.restore-{}.tmp", std::process::id()));
    if tmp_copy.exists() {
        let _ = std::fs::remove_file(&tmp_copy);
    }
    let copied = std::fs::copy(from_backup, &tmp_copy)?;
    let src_len = std::fs::metadata(from_backup)?.len();
    if copied != src_len {
        let _ = std::fs::remove_file(&tmp_copy);
        return Err(PersonalError::internal("restore temp copy byte count mismatch"));
    }
    crate::mtrace_export::set_restrictive_file_perms(&tmp_copy);

    if let Err(e) = std::fs::rename(&tmp_copy, &paths.db_path) {
        let _ = std::fs::remove_file(&tmp_copy);
        return Err(PersonalError::business("MTX-RESTORE-RENAME-FAILED", format!("atomic replace of memory.db failed: {e}")));
    }
    // Remove stale WAL/SHM sidecars belonging to the replaced DB inode.
    let _ = std::fs::remove_file(sidecar_path(&paths.db_path, "-wal"));
    let _ = std::fs::remove_file(sidecar_path(&paths.db_path, "-shm"));

    // 5. Reopen cleanly (set WAL pragmas + checkpoint truncate) and verify.
    {
        let rw = open_rw_conn(&paths.db_path)?;
        rw.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_checkpoint(TRUNCATE);")?;
    }
    let post_check = restore_check_sync(&paths.db_path)?;
    if post_check["ok"].as_bool() != Some(true) {
        return Err(PersonalError::business("MTX-RESTORE-VERIFY-FAILED", format!("restored DB failed post-check (pre-restore backup saved at {}): {post_check}", pre_backup_path.display())));
    }

    Ok(serde_json::json!({
        "status": "restored",
        "db_path": paths.db_path.display().to_string(),
        "restored_from": from_backup.display().to_string(),
        "pre_restore_backup": if pre_backup_path.exists() { Some(pre_backup_path.display().to_string()) } else { None },
        "integrity_check": post_check["integrity_check"],
        "counts": post_check["counts"],
        "restored_at": now_micros(),
        "note": "恢复已完成。下次启动 serve 或 MCP 子进程时会自动打开新恢复的 memory.db。",
    }))
}

fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn month_key(ts_micros: &str) -> String {
    let b = ts_micros.as_bytes();
    if b.len() >= 7 && b[..4].iter().all(|c| c.is_ascii_digit()) && b[4] == b'-' && b[5..7].iter().all(|c| c.is_ascii_digit()) {
        ts_micros[..7].to_string()
    } else {
        "unknown-date".to_string()
    }
}

fn day_key(ts_micros: &str) -> String {
    let m = ts_micros.replace('-', "");
    let digits: String = m.chars().take(8).map(|c| if c.is_ascii_digit() { c } else { '0' }).collect();
    if digits.len() == 8 { digits } else { "00000000".into() }
}

pub async fn export_markdown_readable(engine: &PersonalEngine) -> LocalResult<serde_json::Value> {
    let root = engine.root_dir().to_path_buf();
    let stamp = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let dir_name = format!("markdown-export-{stamp}");

    struct EpLite {
        episode_id: String,
        space_id: String,
        session_id: Option<String>,
        source_kind: String,
        trust_tier: String,
        modality: String,
        polarity: String,
        occurred_from: String,
        created_at: String,
        content_json: Option<String>,
        blob_sha256: Option<String>,
        blob_bytes: Option<i64>,
        sensitivity: String,
        erased_at: Option<String>,
    }

    let eps: Vec<EpLite> = engine.db().read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT episode_id, space_id, session_id, source_kind, trust_tier, modality, polarity, occurred_from, created_at, content_json, blob_sha256, blob_bytes, sensitivity, erased_at \
             FROM episodes ORDER BY occurred_from DESC, episode_id ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok(EpLite {
            episode_id: r.get(0)?, space_id: r.get(1)?, session_id: r.get(2)?,
            source_kind: r.get(3)?, trust_tier: r.get(4)?, modality: r.get(5)?, polarity: r.get(6)?,
            occurred_from: r.get(7)?, created_at: r.get(8)?, content_json: r.get(9)?,
            blob_sha256: r.get(10)?, blob_bytes: r.get(11)?, sensitivity: r.get(12)?, erased_at: r.get(13)?,
        }))?;
        Ok(rows.flatten().collect())
    }).await?;

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut index_md = String::new();
    index_md.push_str("# MemTrace 个人记忆可读导出（Markdown / JSONL）\n\n");
    index_md.push_str(&format!("- 导出时间：{}\n- 说明：本导出供人类阅读、Obsidian 浏览或文本归档使用，**不包含完整时序图谱与双时态关系**。跨电脑或与团队版迁移请使用 `.mtrace` 迁移包。\n", now_micros()));
    index_md.push_str("- 已擦除的情景只导出墓碑说明（不含正文与原文哈希），不可从本导出恢复。\n\n");

    let mut non_erased = 0usize;
    let mut tombstones = 0usize;
    let mut tombstone_lines = String::new();
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut jsonl_lines = String::new();

    for ep in &eps {
        let m = month_key(&ep.occurred_from);
        let d = day_key(&ep.occurred_from);
        let short_hex: String = ep.episode_id.replace('-', "").chars().take(12).collect();
        let erased = ep.erased_at.is_some();

        let sub = if erased { "tombstones" } else { "episodes" };
        let rel_md = format!("{sub}/{m}/{d}-{short_hex}.md");
        let title_text = if erased {
            "已擦除情景（墓碑）".to_string()
        } else {
            ep.content_json.as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .and_then(|v| v.get("inline_text").and_then(|t| t.as_str()).map(str::to_string))
                .unwrap_or_else(|| "情景记录".to_string())
        };
        let first_line: String = title_text.lines().next().unwrap_or("情景记录").chars().take(60).collect();
        let title_safe = if first_line.trim().is_empty() { "情景记录".to_string() } else { first_line };

        let mut md = String::new();
        md.push_str("---\n");
        md.push_str(&format!("episode_id: {}\n", yaml_str(&ep.episode_id)));
        md.push_str(&format!("space_id: {}\n", yaml_str(&ep.space_id)));
        md.push_str(&format!("created_at: {}\n", yaml_str(&ep.created_at)));
        md.push_str(&format!("occurred_from: {}\n", yaml_str(&ep.occurred_from)));
        md.push_str(&format!("source_kind: {}\n", yaml_str(&ep.source_kind)));
        md.push_str(&format!("trust_tier: {}\n", yaml_str(&ep.trust_tier)));
        md.push_str(&format!("modality: {}\n", yaml_str(&ep.modality)));
        md.push_str(&format!("sensitivity: {}\n", yaml_str(&ep.sensitivity)));
        if let Some(sid) = &ep.session_id {
            md.push_str(&format!("session_id: {}\n", yaml_str(sid)));
        }
        md.push_str(&format!("erased: {}\n", if erased { "true" } else { "false" }));
        if let Some(eat) = &ep.erased_at {
            md.push_str(&format!("erased_at: {}\n", yaml_str(eat)));
        }
        md.push_str("---\n\n");

        if erased {
            tombstones += 1;
            md.push_str("# 已擦除情景（不可逆墓碑）\n\n> 此情景记忆已被擦除，原始正文与内容哈希不在数据库或本导出中。此处仅保留时间、来源等元数据墓碑。\n");
            tombstone_lines.push_str(&format!("- `{occ}` · 已擦除（id `{short_id}`） → [{name}]({rel_md})\n",
                occ = ep.occurred_from.chars().take(16).collect::<String>(),
                short_id = &ep.episode_id[..8.min(ep.episode_id.len())],
                name = rel_md.rsplit('/').next().unwrap_or("tombstone.md"),
            ));
            jsonl_lines.push_str(&serde_json::json!({
                "episode_id": ep.episode_id, "space_id": ep.space_id, "occurred_from": ep.occurred_from,
                "erased": true, "source_kind": ep.source_kind,
            }).to_string());
            jsonl_lines.push('\n');
        } else {
            non_erased += 1;
            md.push_str(&format!("# {title_safe}\n\n"));
            if let Some(cj) = &ep.content_json {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(cj) {
                    if let Some(t) = v.get("inline_text").and_then(|x| x.as_str()) {
                        md.push_str(t);
                        md.push_str("\n\n");
                    } else if let Some(ij) = v.get("inline_json") {
                        md.push_str("```json\n");
                        md.push_str(&serde_json::to_string_pretty(ij).unwrap_or_else(|_| ij.to_string()));
                        md.push_str("\n```\n\n");
                    }
                }
            } else if let Some(bs) = &ep.blob_sha256 {
                md.push_str(&format!("> 此情景为外部二进制附件（{bs}，字节数 {}）。附件原文件保存在数据目录 `blobs/sha256/` 下。\n\n", ep.blob_bytes.unwrap_or(0)));
            }
            md.push_str("---\n\n## 元数据\n\n");
            md.push_str(&format!("- 主体/立场：{}\n- 模态：{}\n- 极性：{}\n- 空间 ID：`{}`\n", ep.trust_tier, ep.modality, ep.polarity, ep.space_id));

            let summary: String = title_safe.replace('[', "［").replace(']', "］");
            grouped.entry(m).or_default().push(format!("- `{occ}` [{summary}]({rel_md}) `{src_kind}`", occ = ep.occurred_from.chars().take(16).collect::<String>(), rel_md = rel_md, src_kind = ep.source_kind, summary = summary));

            jsonl_lines.push_str(&serde_json::json!({
                "episode_id": ep.episode_id, "space_id": ep.space_id, "created_at": ep.created_at,
                "occurred_from": ep.occurred_from, "source_kind": ep.source_kind, "trust_tier": ep.trust_tier,
                "modality": ep.modality, "erased": false, "text": title_text,
            }).to_string());
            jsonl_lines.push('\n');
        }
        files.insert(rel_md, md.into_bytes());
    }

    index_md.push_str(&format!("- 有效情景：{non_erased} 条\n- 已擦除墓碑：{tombstones} 条\n\n## 按月浏览\n\n"));
    for (m, lines) in &grouped {
        index_md.push_str(&format!("### {m}\n\n"));
        for l in lines {
            index_md.push_str(l);
            index_md.push('\n');
        }
        index_md.push('\n');
    }
    index_md.push_str("## 已擦除墓碑（不含正文）\n\n");
    if tombstone_lines.is_empty() {
        index_md.push_str("无。\n");
    } else {
        index_md.push_str(&tombstone_lines);
    }

    files.insert("index.md".to_string(), index_md.into_bytes());
    files.insert("episodes.jsonl".to_string(), jsonl_lines.into_bytes());

    let export_dir = root.join("exports").join(&dir_name);
    if export_dir.exists() {
        std::fs::remove_dir_all(&export_dir)?;
    }
    write_dir_files_safe(&files, &export_dir)?;

    let archive_name = format!("{dir_name}.tar");
    let exports_root = root.join("exports");
    std::fs::create_dir_all(&exports_root)?;
    let tar_bytes = build_plain_tar_bytes(&files)?;
    let tar_tmp = exports_root.join(format!(".{archive_name}.tmp-{}", std::process::id()));
    std::fs::write(&tar_tmp, &tar_bytes)?;
    std::fs::rename(&tar_tmp, exports_root.join(&archive_name))?;
    crate::mtrace_export::set_restrictive_file_perms(&exports_root.join(&archive_name));

    Ok(serde_json::json!({
        "status": "completed",
        "export_dir": export_dir.display().to_string(),
        "archive_name": archive_name,
        "archive_size_bytes": tar_bytes.len() as u64,
        "non_erased_count": non_erased,
        "tombstone_count": tombstones,
        "file_count": files.len(),
        "note": "已生成带 YAML frontmatter 的 Markdown、月度 index.md 与 episodes.jsonl（打包为 .tar 供下载）。",
    }))
}

fn write_dir_files_safe(files: &BTreeMap<String, Vec<u8>>, dir: &Path) -> LocalResult<()> {
    std::fs::create_dir_all(dir)?;
    for (rel, bytes) in files {
        if rel.is_empty() || rel.contains("..") || rel.starts_with("/") || rel.contains('\\') || rel.starts_with(".") {
            return Err(PersonalError::internal(format!("unsafe generated relative path '{rel}'")));
        }
        if rel.contains("..") || rel.starts_with('/') || rel.contains('\\') {
            return Err(PersonalError::internal(format!("unsafe generated path '{rel}'")));
        }
        let dest = dir.join(rel);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(&dest, bytes)?;
    }
    Ok(())
}

fn build_plain_tar_bytes(files: &BTreeMap<String, Vec<u8>>) -> LocalResult<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for (rel, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("").map_err(|e| PersonalError::internal(e.to_string()))?;
        header.set_groupname("").map_err(|e| PersonalError::internal(e.to_string()))?;
        header.set_path(rel).map_err(|e| PersonalError::internal(e.to_string()))?;
        header.set_cksum();
        builder.append(&header, data.as_slice()).map_err(|e| PersonalError::internal(format!("tar append {rel}: {e}")))?;
    }
    builder.finish().map_err(|e| PersonalError::internal(e.to_string()))?;
    builder.into_inner().map_err(|e| PersonalError::internal(e.to_string()))
}

pub fn export_archive_dir_for(root: &Path) -> PathBuf {
    root.join("exports")
}


