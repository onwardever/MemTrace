use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use memtrace_core::embed::EmbeddingProfile;
use memtrace_core::hash::{scope_hash, sha_tag};
use memtrace_core::procedure::default_predicates;
use memtrace_core::search_text::to_index_terms;

use crate::ddl::{INIT_SQL, SCHEMA_VERSION};
use crate::error::{LocalResult, PersonalError};

pub fn to_micros_str(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

pub fn now_micros() -> String {
    to_micros_str(Utc::now())
}

pub fn parse_dt(s: &str) -> LocalResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| PersonalError::invalid_params(format!("invalid RFC3339 timestamp '{s}': {e}")))
}

pub fn to_micros_input(s: &str) -> LocalResult<String> {
    Ok(to_micros_str(parse_dt(s)?))
}

pub struct DbPaths {
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub backups_dir: PathBuf,
    pub keys_dir: PathBuf,
    pub blobs_dir: PathBuf,
}

impl DbPaths {
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        Self {
            db_path: root.join("memory.db"),
            backups_dir: root.join("backups"),
            keys_dir: root.join("keys"),
            blobs_dir: root.join("blobs"),
            root,
        }
    }
}

fn apply_rw_pragmas(conn: &Connection) -> LocalResult<()> {
    // mmap_size reserves virtual address space only: clean file-backed pages are reclaimed by the OS
    // under memory pressure (never anonymous heap), while avoiding per-4KB pread() syscall storms.
    // 4 GiB virtual window covers multi-GB personal databases on 64-bit desktop targets.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;\n\
         PRAGMA synchronous=NORMAL;\n\
         PRAGMA foreign_keys=ON;\n\
         PRAGMA busy_timeout=8000;\n\
         PRAGMA temp_store=MEMORY;\n\
         PRAGMA mmap_size=4294967296;\n\
         PRAGMA cache_size=-32768;\n",
    )?;
    Ok(())
}

fn apply_ro_pragmas(conn: &Connection) -> LocalResult<()> {
    conn.execute_batch("PRAGMA foreign_keys=ON;\nPRAGMA busy_timeout=8000;\nPRAGMA query_only=ON;\nPRAGMA mmap_size=4294967296;\nPRAGMA cache_size=-8192;\nPRAGMA temp_store=MEMORY;\n")?;
    Ok(())
}

pub fn open_rw_conn(path: &Path) -> LocalResult<Connection> {
    let conn = Connection::open(path)?;
    apply_rw_pragmas(&conn)?;
    Ok(conn)
}

pub fn open_ro_conn(path: &Path) -> LocalResult<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    apply_ro_pragmas(&conn)?;
    Ok(conn)
}

pub fn online_snapshot(conn: &Connection, dest: &Path) -> LocalResult<u64> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("db.partial");
    if tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
    }
    {
        let mut dst_conn = Connection::open(&tmp)?;
        let backup = rusqlite::backup::Backup::new(conn, &mut dst_conn)
            .map_err(|e| PersonalError::internal(format!("open backup handle failed: {e}")))?;
        backup
            .run_to_completion(64, Duration::from_millis(25), None)
            .map_err(|e| PersonalError::internal(format!("online backup failed: {e}")))?;
    }
    std::fs::rename(&tmp, dest)?;
    let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(size)
}

pub fn run_migrations(conn: &mut Connection, paths: &DbPaths) -> LocalResult<Vec<PathBuf>> {
    let mut snapshots = Vec::new();
    let current: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(PersonalError::business(
            "MTX-UNSUPPORTED-SCHEMA-VERSION",
            format!("database user_version {current} is newer than supported {SCHEMA_VERSION}"),
        ));
    }
    if current < SCHEMA_VERSION {
        let table_cnt: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )?;
        if table_cnt > 0 {
            std::fs::create_dir_all(&paths.backups_dir)?;
            let stamp = Utc::now().format("%Y%m%d-%H%M%S%.3f").to_string().replace('.', "");
            let dest = paths.backups_dir.join(format!("pre-migrate-v{current}-to-v{SCHEMA_VERSION}-{stamp}.db"));
            online_snapshot(conn, &dest)?;
            snapshots.push(dest);
        }
        let tx = conn.transaction()?;
        if table_cnt == 0 {
            tx.execute_batch(INIT_SQL)?;
            tx.execute_batch(crate::ddl::ENTITY_GOVERNANCE_DDL)?;
            tx.execute_batch(crate::ddl::ADJUDICATIONS_DDL)?;
        } else {
            let mut v = current;
            while v < SCHEMA_VERSION {
                match v {
                    1 => tx.execute_batch(crate::ddl::MIGRATE_V1_TO_V2_SQL)?,
                    2 => tx.execute_batch(crate::ddl::MIGRATE_V2_TO_V3_SQL)?,
                    3 => tx.execute_batch(crate::ddl::MIGRATE_V3_TO_V4_SQL)?,
                    other => return Err(PersonalError::internal(format!("missing personal schema migration from user_version {other}"))),
                }
                v += 1;
            }
            meta_set(&tx, "schema_version", &SCHEMA_VERSION.to_string())?;
        }
        tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
        tx.commit()?;
    }
    Ok(snapshots)
}

pub fn meta_get(conn: &Connection, key: &str) -> LocalResult<Option<String>> {
    let r = conn.query_row("SELECT value FROM meta_kv WHERE key=?1", params![key], |r| r.get::<_, String>(0));
    match r {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn meta_set(conn: &Connection, key: &str, value: &str) -> LocalResult<()> {
    conn.execute(
        "INSERT INTO meta_kv(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn next_space_seq(conn: &Connection) -> LocalResult<i64> {
    let cur: i64 = match meta_get(conn, "next_space_seq")? {
        Some(s) => s.parse::<i64>().map_err(|_| PersonalError::internal("corrupt next_space_seq"))?,
        None => 2,
    };
    meta_set(conn, "next_space_seq", &(cur + 1).to_string())?;
    Ok(cur)
}

#[derive(Debug, Clone)]
pub struct CommitReceipt {
    pub commit_id: Uuid,
    pub branch_id: Uuid,
    pub local_seq: i64,
    pub space_seq: i64,
    pub batch_hash: String,
}

#[allow(clippy::too_many_arguments)]
pub fn commit_on_branch(
    conn: &Connection,
    space_id: Uuid,
    branch_id: Uuid,
    author_principal: &str,
    actor_agent: &str,
    reason: &str,
    payload_seed: &str,
    expected_head_local_seq: Option<i64>,
) -> LocalResult<CommitReceipt> {
    let row: Option<(i64, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT b.head_local_seq, b.head_commit_id, c.batch_hash FROM branches b \
             LEFT JOIN space_commits c ON c.commit_id = b.head_commit_id \
             WHERE b.space_id=?1 AND b.branch_id=?2",
            params![space_id.to_string(), branch_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let (head_seq, parent_cid_s, prev_hash) = row.ok_or_else(|| PersonalError::not_found(format!("branch {branch_id} not found")))?;
    if let Some(expected) = expected_head_local_seq {
        if expected != head_seq {
            return Err(PersonalError::business(
                "MTX-BRANCH-HEAD-CONFLICT",
                format!("concurrent branch head advanced: expected {expected}, actual {head_seq}"),
            ));
        }
    }
    let parent_cid: Option<Uuid> = parent_cid_s.and_then(|s| Uuid::parse_str(&s).ok());
    let new_local_seq = head_seq + 1;
    let space_seq = next_space_seq(conn)?;
    let commit_id = Uuid::now_v7();
    let committed_at = now_micros();
    let batch_hash = sha_tag(format!("{payload_seed}|{space_id}|{branch_id}|{new_local_seq}|{space_seq}").as_bytes());
    let reason_c: String = reason.chars().take(1024).collect();

    conn.execute(
        "INSERT INTO space_commits(commit_id, space_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'1',?11,?12)",
        params![
            commit_id.to_string(), space_id.to_string(), branch_id.to_string(), new_local_seq, space_seq,
            parent_cid.map(|u| u.to_string()), committed_at, author_principal, actor_agent, reason_c, prev_hash, batch_hash,
        ],
    )?;
    conn.execute(
        "UPDATE branches SET head_local_seq=?1, head_commit_id=?2 WHERE space_id=?3 AND branch_id=?4",
        params![new_local_seq, commit_id.to_string(), space_id.to_string(), branch_id.to_string()],
    )?;

    Ok(CommitReceipt { commit_id, branch_id, local_seq: new_local_seq, space_seq, batch_hash })
}

#[allow(clippy::too_many_arguments)]
pub fn append_branch_event(
    conn: &Connection,
    space_id: Uuid,
    branch_id: Uuid,
    assertion_id: Uuid,
    event_seq: i64,
    revision_id: Option<Uuid>,
    state: &str,
    commit_id: Uuid,
    tx_from: &str,
) -> LocalResult<()> {
    conn.execute(
        "INSERT INTO branch_assertion_events(space_id, branch_id, assertion_id, event_seq, revision_id, state, commit_id, tx_from) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            space_id.to_string(), branch_id.to_string(), assertion_id.to_string(), event_seq,
            revision_id.map(|u| u.to_string()), state, commit_id.to_string(), tx_from,
        ],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn append_audit(
    conn: &Connection,
    tenant_id: Uuid,
    actor: &str,
    action: &str,
    space_id: Option<Uuid>,
    target_type: Option<&str>,
    target_id: Option<&str>,
    decision: &str,
) -> LocalResult<String> {
    let prev_hash: Option<String> = conn
        .query_row("SELECT hash FROM audit_log ORDER BY audit_seq DESC LIMIT 1", [], |r| r.get(0))
        .ok();
    let created_at = now_micros();
    let body = format!(
        "{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
        prev_hash.as_deref().unwrap_or(""),
        actor, action,
        space_id.map(|u| u.to_string()).unwrap_or_default(),
        target_type.unwrap_or(""), target_id.unwrap_or(""), decision,
    );
    let hash = sha_tag(format!("{body}|{created_at}").as_bytes());
    conn.execute(
        "INSERT INTO audit_log(tenant_id, actor_principal_id, action, space_id, target_type, target_id, decision, request_hash, prev_hash, hash, created_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            tenant_id.to_string(), actor, action, space_id.map(|u| u.to_string()), target_type, target_id,
            decision, sha_tag(body.as_bytes()), prev_hash, hash, created_at,
        ],
    )?;
    Ok(hash)
}

pub fn upsert_search_doc(conn: &Connection, item_kind: &str, item_id: &str, title_text: &str, body_text: &str) -> LocalResult<()> {
    let title_terms = to_index_terms(title_text);
    let body_terms = to_index_terms(body_text);
    let existing: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT doc_id, title_terms, body_terms FROM search_docs WHERE item_kind=?1 AND item_id=?2",
            params![item_kind, item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    if let Some((doc_id, old_t, old_b)) = existing {
        if old_t == title_terms && old_b == body_terms {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO items_fts(items_fts, rowid, title_terms, body_terms) VALUES('delete', ?1, ?2, ?3)",
            params![doc_id, old_t, old_b],
        )?;
        conn.execute(
            "UPDATE search_docs SET title_terms=?1, body_terms=?2 WHERE doc_id=?3",
            params![title_terms, body_terms, doc_id],
        )?;
        conn.execute(
            "INSERT INTO items_fts(rowid, title_terms, body_terms) VALUES(?1, ?2, ?3)",
            params![doc_id, title_terms, body_terms],
        )?;
    } else {
        conn.execute(
            "INSERT INTO search_docs(item_kind, item_id, title_terms, body_terms) VALUES(?1, ?2, ?3, ?4)",
            params![item_kind, item_id, title_terms, body_terms],
        )?;
        let doc_id: i64 = conn.query_row("SELECT last_insert_rowid()", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO items_fts(rowid, title_terms, body_terms) VALUES(?1, ?2, ?3)",
            params![doc_id, title_terms, body_terms],
        )?;
    }
    Ok(())
}

pub fn remove_search_doc(conn: &Connection, item_kind: &str, item_id: &str) -> LocalResult<()> {
    let existing: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT doc_id, title_terms, body_terms FROM search_docs WHERE item_kind=?1 AND item_id=?2",
            params![item_kind, item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    if let Some((doc_id, old_t, old_b)) = existing {
        conn.execute(
            "INSERT INTO items_fts(items_fts, rowid, title_terms, body_terms) VALUES('delete', ?1, ?2, ?3)",
            params![doc_id, old_t, old_b],
        )?;
        conn.execute("DELETE FROM search_docs WHERE doc_id=?1", params![doc_id])?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct BootstrapInfo {
    pub tenant_id: Uuid,
    pub space_id: Uuid,
    pub branch_id: Uuid,
    pub self_entity_id: Uuid,
    pub created_new: bool,
    pub snapshots: Vec<PathBuf>,
}

pub fn ensure_database_initialized(paths: &DbPaths) -> LocalResult<BootstrapInfo> {
    std::fs::create_dir_all(&paths.root)?;
    std::fs::create_dir_all(&paths.keys_dir)?;
    std::fs::create_dir_all(&paths.blobs_dir)?;
    let mut conn = open_rw_conn(&paths.db_path)?;
    let snapshots = run_migrations(&mut conn, paths)?;

    if let Some(sid_s) = meta_get(&conn, "default_space_id")? {
        let tenant_id = meta_get(&conn, "tenant_id")?
            .and_then(|s| Uuid::parse_str(&s).ok())
            .ok_or_else(|| PersonalError::internal("missing tenant_id in initialized db"))?;
        let space_id = Uuid::parse_str(&sid_s).map_err(|_| PersonalError::internal("invalid default_space_id"))?;
        let branch_id = meta_get(&conn, "default_branch_id")?
            .and_then(|s| Uuid::parse_str(&s).ok())
            .ok_or_else(|| PersonalError::internal("missing default_branch_id"))?;
        let self_entity_id = meta_get(&conn, "self_entity_id")?
            .and_then(|s| Uuid::parse_str(&s).ok())
            .unwrap_or_else(Uuid::nil);
        return Ok(BootstrapInfo { tenant_id, space_id, branch_id, self_entity_id, created_new: false, snapshots });
    }

    let tx = conn.transaction()?;
    let tenant_id = Uuid::now_v7();
    let space_id = Uuid::now_v7();
    let branch_id = Uuid::now_v7();
    let commit_id = Uuid::now_v7();
    let self_entity_id = Uuid::now_v7();
    let now = now_micros();

    tx.execute(
        "INSERT INTO spaces(space_id, name, owner_principal_id, space_kind, ontology_version, policy_config_json, default_branch_id, created_at) \
         VALUES(?1, '个人记忆库', 'local:owner', 'agent_experience', '1', '{}', ?2, ?3)",
        params![space_id.to_string(), branch_id.to_string(), now],
    )?;
    tx.execute(
        "INSERT INTO branches(branch_id, space_id, name, parent_branch_id, fork_parent_local_seq, head_local_seq, head_commit_id, status, created_at) \
         VALUES(?1, ?2, 'main', NULL, NULL, 1, ?3, 'active', ?4)",
        params![branch_id.to_string(), space_id.to_string(), commit_id.to_string(), now],
    )?;
    let init_hash = sha_tag(format!("init:{space_id}:{branch_id}").as_bytes());
    tx.execute(
        "INSERT INTO space_commits(commit_id, space_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash) \
         VALUES(?1, ?2, ?3, 1, 1, NULL, ?4, 'local:owner', NULL, 'space init', '1', NULL, ?5)",
        params![commit_id.to_string(), space_id.to_string(), branch_id.to_string(), now, init_hash],
    )?;
    tx.execute(
        "UPDATE spaces SET default_branch_id=?1 WHERE space_id=?2",
        params![branch_id.to_string(), space_id.to_string()],
    )?;

    for (pid, vt, card, dims, auth_pol) in default_predicates() {
        let dims_vec: Vec<String> = dims.into_iter().map(str::to_string).collect();
        let dims_json = serde_json::to_string(&dims_vec).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "INSERT INTO predicate_defs(space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims_json, authority_policy, mutually_exclusive_with_json, pii_class, ontology_version) \
             VALUES(?1, ?2, ?3, ?4, 'state', ?5, ?6, '[]', 'none', '1')",
            params![space_id.to_string(), pid, vt, card, dims_json, auth_pol],
        )?;
    }

    tx.execute(
        "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) \
         VALUES(?1, ?2, 'Person', '用户本人', '用户本人', ?3)",
        params![self_entity_id.to_string(), space_id.to_string(), now],
    )?;

    let prof = EmbeddingProfile::local_default();
    let prof_json = serde_json::to_string(&prof.to_manifest_json()).unwrap_or_else(|_| "{}".into());
    meta_set(&tx, "schema_version", &SCHEMA_VERSION.to_string())?;
    meta_set(&tx, "tenant_id", &tenant_id.to_string())?;
    meta_set(&tx, "default_space_id", &space_id.to_string())?;
    meta_set(&tx, "default_branch_id", &branch_id.to_string())?;
    meta_set(&tx, "self_entity_id", &self_entity_id.to_string())?;
    meta_set(&tx, "local_principal_id", "local:owner")?;
    meta_set(&tx, "next_space_seq", "2")?;
    meta_set(&tx, "vector_dim", &prof.dim.to_string())?;
    meta_set(&tx, "embedding_profile_json", &prof_json)?;
    meta_set(&tx, "redact_secrets", "true")?;

    append_audit(&tx, tenant_id, "local:owner", "space.init", Some(space_id), Some("space"), Some(&space_id.to_string()), "allow")?;
    tx.commit()?;

    Ok(BootstrapInfo { tenant_id, space_id, branch_id, self_entity_id, created_new: true, snapshots })
}

type BoxedWriteFn = Box<dyn FnOnce(&Connection) -> LocalResult<Box<dyn Any + Send>> + Send>;

struct WriteJob {
    f: BoxedWriteFn,
    reply: oneshot::Sender<LocalResult<Box<dyn Any + Send>>>,
}

pub fn session_lock_path_for(db_path: &Path) -> PathBuf {
    db_path.parent().unwrap_or_else(|| Path::new(".")).join("session.lock")
}

fn open_session_shared_lock(db_path: &Path) -> LocalResult<Connection> {
    let lock_path = session_lock_path_for(db_path);
    let conn = Connection::open(&lock_path)?;
    conn.execute_batch(
        "PRAGMA journal_mode=DELETE; PRAGMA synchronous=OFF; PRAGMA busy_timeout=3000;          CREATE TABLE IF NOT EXISTS session_lock_marker(id INTEGER PRIMARY KEY); BEGIN DEFERRED;",
    )?;
    let _: i64 = conn.query_row("SELECT COUNT(*) FROM session_lock_marker", [], |r| r.get(0))?;
    Ok(conn)
}

pub struct SessionExclusiveGuard {
    conn: Option<Connection>,
}

impl Drop for SessionExclusiveGuard {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            let _ = c.execute_batch("ROLLBACK");
            drop(c);
        }
    }
}

/// Acquires an OS-level exclusive lock on session.lock; fails with MTX-DATABASE-IN-USE
/// if any live DbHandle (serve or stdio MCP) holds its shared session lock on this data dir.
pub fn acquire_exclusive_session_lock(db_path: &Path) -> LocalResult<SessionExclusiveGuard> {
    let lock_path = session_lock_path_for(db_path);
    let conn = Connection::open(&lock_path)?;
    conn.execute_batch("PRAGMA busy_timeout=0; PRAGMA journal_mode=DELETE; PRAGMA locking_mode=EXCLUSIVE;")?;
    conn.execute_batch("BEGIN EXCLUSIVE; CREATE TABLE IF NOT EXISTS session_lock_marker(id INTEGER PRIMARY KEY); UPDATE session_lock_marker SET id=id WHERE 0;")
        .map_err(|e| PersonalError::business("MTX-DATABASE-IN-USE", format!("memory database is currently open by a serve or MCP process; exit all AI sessions and stop serve before restore ({e})")))?;
    Ok(SessionExclusiveGuard { conn: Some(conn) })
}

pub struct DbHandle {
    db_path: PathBuf,
    pub read_only: bool,
    tx: mpsc::Sender<WriteJob>,
    ro_pool: Arc<Mutex<Vec<Connection>>>,
    ro_limit: usize,
    writer_join: Mutex<Option<std::thread::JoinHandle<()>>>,
    session_lock_conn: Mutex<Option<Connection>>,
}

impl DbHandle {
    pub fn start(db_path: &Path, read_only: bool) -> LocalResult<Arc<Self>> {
        let (tx, mut rx) = mpsc::channel::<WriteJob>(256);
        let writer_path = db_path.to_path_buf();
        let session_lock_conn = open_session_shared_lock(db_path)?;
        let writer_handle = std::thread::Builder::new()
            .name("memtrace-personal-writer".into())
            .spawn(move || {
                let mut conn = match open_rw_conn(&writer_path) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::error!(error = %e.public_message(), "failed to open SQLite writer connection");
                        return;
                    }
                };
                while let Some(job) = rx.blocking_recv() {
                    let res = catch_unwind(AssertUnwindSafe(|| {
                        let tx = conn.transaction()?;
                        match (job.f)(&tx) {
                            Ok(v) => {
                                tx.commit()?;
                                Ok(v)
                            }
                            Err(e) => Err(e),
                        }
                    }));
                    let out = match res {
                        Ok(r) => r,
                        Err(_) => Err(PersonalError::internal("write task panicked; transaction rolled back")),
                    };
                    let _ = job.reply.send(out);
                }
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            })
            .map_err(|e| PersonalError::internal(format!("spawn writer thread failed: {e}")))?;

        let mut initial_ro = Vec::new();
        for _ in 0..2 {
            if let Ok(c) = open_ro_conn(db_path) {
                initial_ro.push(c);
            }
        }

        Ok(Arc::new(Self {
            db_path: db_path.to_path_buf(),
            read_only,
            tx,
            ro_pool: Arc::new(Mutex::new(initial_ro)),
            ro_limit: 4,
            writer_join: Mutex::new(Some(writer_handle)),
            session_lock_conn: Mutex::new(Some(session_lock_conn)),
        }))
    }

    pub async fn write<T, F>(&self, f: F) -> LocalResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> LocalResult<T> + Send + 'static,
    {
        if self.read_only {
            return Err(PersonalError::scope_denied("database handle opened in --read-only mode"));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let job = WriteJob {
            f: Box::new(move |conn| f(conn).map(|v| Box::new(v) as Box<dyn Any + Send>)),
            reply: reply_tx,
        };
        self.tx.send(job).await.map_err(|_| PersonalError::internal("SQLite writer actor is not running"))?;
        let boxed = reply_rx.await.map_err(|_| PersonalError::internal("SQLite writer reply channel closed"))??;
        boxed.downcast::<T>().map(|b| *b).map_err(|_| PersonalError::internal("SQLite write result downcast mismatch"))
    }

    /// Enqueues a no-op write barrier and waits for it to complete, guaranteeing
    /// that all write transactions queued before this call have been committed.
    pub async fn barrier(&self) -> LocalResult<()> {
        if self.read_only {
            return Ok(());
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let job = WriteJob {
            f: Box::new(|_conn| Ok(Box::new(()) as Box<dyn Any + Send>)),
            reply: reply_tx,
        };
        self.tx.send(job).await.map_err(|_| PersonalError::internal("SQLite writer actor is not running"))?;
        let _ = reply_rx.await.map_err(|_| PersonalError::internal("SQLite writer barrier dropped"))??;
        Ok(())
    }

    /// Waits for all queued writes to commit, then runs `PRAGMA wal_checkpoint(TRUNCATE)` on a
    /// dedicated short-lived connection (outside any writer-actor transaction).
    pub async fn checkpoint_wal_truncate(&self) -> LocalResult<()> {
        if self.read_only {
            return Ok(());
        }
        self.barrier().await?;
        let db_path = self.db_path.clone();
        tokio::task::spawn_blocking(move || -> LocalResult<()> {
            let conn = open_rw_conn(&db_path)?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            Ok(())
        })
        .await
        .map_err(|e| PersonalError::internal(format!("checkpoint task join failed: {e}")))??;
        Ok(())
    }

    pub async fn read<T, F>(&self, f: F) -> LocalResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> LocalResult<T> + Send + 'static,
    {
        let conn_opt = { self.ro_pool.lock().ok().and_then(|mut p| p.pop()) };
        let conn = match conn_opt {
            Some(c) => c,
            None => open_ro_conn(&self.db_path)?,
        };
        let pool = self.ro_pool.clone();
        let limit = self.ro_limit;
        let (conn_back, res) = tokio::task::spawn_blocking(move || {
            let r = catch_unwind(AssertUnwindSafe(|| f(&conn)))
                .unwrap_or_else(|_| Err(PersonalError::internal("read task panicked")));
            (conn, r)
        })
        .await
        .map_err(|e| PersonalError::internal(format!("read join error: {e}")))?;
        if let Ok(mut p) = pool.lock() {
            if p.len() < limit {
                p.push(conn_back);
            }
        }
        res
    }
}

impl Drop for DbHandle {
    fn drop(&mut self) {
        let (dtx, drx) = mpsc::channel(1);
        drop(drx);
        let old_tx = std::mem::replace(&mut self.tx, dtx);
        drop(old_tx);
        if let Ok(mut p) = self.ro_pool.lock() {
            p.clear();
        }
        if let Ok(mut j) = self.writer_join.lock() {
            if let Some(h) = j.take() {
                let _ = h.join();
            }
        }
        if let Ok(mut s) = self.session_lock_conn.lock() {
            if let Some(c) = s.take() {
                let _ = c.execute_batch("ROLLBACK");
                drop(c);
            }
        }
    }
}

pub fn scope_hash_of(scope: &Value) -> LocalResult<String> {
    Ok(scope_hash(scope)?)
}

pub fn branch_committed_at_for_seq(conn: &Connection, branch_id: Uuid, seq: i64) -> LocalResult<Option<String>> {
    let r = conn.query_row(
        "SELECT committed_at FROM space_commits WHERE branch_id=?1 AND local_seq=?2",
        params![branch_id.to_string(), seq],
        |r| r.get::<_, String>(0),
    );
    match r {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn space_branch_meta(conn: &Connection, space_id: Uuid) -> LocalResult<(Uuid, i64, Uuid)> {
    let (bid_s, head_seq, head_cid_s): (String, i64, String) = conn.query_row(
        "SELECT s.default_branch_id, b.head_local_seq, b.head_commit_id FROM spaces s JOIN branches b ON b.branch_id = s.default_branch_id WHERE s.space_id=?1",
        params![space_id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => PersonalError::not_found(format!("space {space_id} not found")),
        other => other.into(),
    })?;
    let bid = Uuid::parse_str(&bid_s).map_err(|_| PersonalError::internal("bad branch uuid"))?;
    let cid = Uuid::parse_str(&head_cid_s).map_err(|_| PersonalError::internal("bad commit uuid"))?;
    Ok((bid, head_seq, cid))
}

pub fn snapshot_for_space(conn: &Connection, space_id: Uuid) -> LocalResult<Value> {
    let (bid, head_seq, cid) = space_branch_meta(conn, space_id)?;
    Ok(json!({
        "space_id": space_id.to_string(),
        "branch_id": bid.to_string(),
        "commit_id": cid.to_string(),
        "local_seq": head_seq,
    }))
}

pub fn meta_all(conn: &Connection) -> LocalResult<BTreeMap<String, String>> {
    let mut stmt = conn.prepare("SELECT key, value FROM meta_kv ORDER BY key")?;
    let mut rows = stmt.query([])?;
    let mut out = BTreeMap::new();
    while let Some(r) = rows.next()? {
        out.insert(r.get(0)?, r.get(1)?);
    }
    Ok(out)
}
